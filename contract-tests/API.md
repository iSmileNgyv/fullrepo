# FullRepo server HTTP contract

Based on `cli/DESIGN.md` section 6 and the "Decisions" sections, and verified by the black-box suite in this
directory (`contract-tests/tests/*.rs`, run with `./run.sh`). Every statement below that is not marked
"(quirk)" is asserted by at least one test. **74 endpoints** (68 covered by tests, 6 task-integration
endpoints documented only).

Contents: 1 conventions - 2 authentication and permissions - 3 error shapes - 4 endpoint inventory -
5 response shapes - 6 cross-cutting behaviour - 7 known quirks - 8 running the tests.

---

## 1. Conventions

* Base URL: `{base}` (e.g. `http://127.0.0.1:8081`). JSON is UTF-8 `application/json` unless stated.
* Repository key `{repoKey}`: `^[a-zA-Z0-9_-]+$`. It is derived from the repository *name* on creation:
  `name.toLowerCase().trim()` with every run of characters outside `[a-z0-9]` replaced by `-` and leading/trailing
  `-` stripped (`Foo_Bar-1` -> `foo-bar-1`). Lookups use the exact stored (lower-case) key; `FOO-BAR-1` is a 404.
  A key must be globally unique (see quirk Q6). Names: 3..100 chars of `[a-zA-Z0-9_-]`.
* **Blob id**: 64 lowercase hex = SHA-256 of the raw bytes. **Commit id**: `^[0-9A-Za-z_-]{1,128}$`
  (v2 ids are 64 hex, dashed UUIDs are also valid, server-side merge commits are 32 hex = UUID without dashes).
  The server never recomputes a commit id.
* **Branch name** (all endpoints, max 255): `^[A-Za-z0-9._/-]+$`, must not contain `..` or `//`, must not start with
  `-` or `/`, must not end with `/` or `.lock`. Slashes are allowed (`feature/x`).
* **Repo-relative file path** (push, tree, history, blame, content): not empty, no NUL, no `\`, not starting with `/`,
  no `X:` drive prefix, no empty component (`a//b`, trailing `/`), no component `.` or `..`, no component equal
  (case-insensitive) to `.fullrepo` or `.git`.
* Dates, three formats:
  * **LocalDateTime** (all `createdAt`/`updatedAt`/`expiresAt`/`lastUsedAt`/`closedAt`/`mergedAt` fields, *not* commits):
    `2026-11-22T23:56:38.700313` - ISO-8601, **no zone**, server-local wall clock, fraction of up to 9 digits
    (trailing zeros trimmed, fraction absent when exactly zero).
  * **Instant** (error body `timestamp`): `2026-11-22T19:56:25.126145Z` - UTC with `Z`, 0/3/6/9 fraction digits.
  * **Commit timestamp** (`timestamp` inside commits, strings): RFC 3339 UTC, exactly milliseconds:
    `2026-01-01T00:00:00.597Z`. Stored verbatim as the client sent it (<= 64 chars); server-created merge commits
    use this format. If a v1 push omits it the server fills `Instant.now().toString()` (variable precision).
* Nulls are serialised (`"description": null`), never omitted, in every response body listed here - **except** that the
  exact key set of each response is as given in section 5 (tests compare key sets, so adding/removing/renaming a field fails).
* Boolean fields `isDefault`/`isCurrent` are serialised as **`default`** and **`current`**.
* Unknown request fields are ignored by v2 request bodies; v1 request bodies are also lenient.

## 2. Authentication and permissions

Three modes; a request may use any of them on every `/api/**` route except where noted.

| Mode | Header | Notes |
|---|---|---|
| JWT bearer | `Authorization: Bearer <accessToken>` | HS256, claims `sub`=email, `userId` (number), `userUid` (string), `iat`, `exp` (**exp-iat = 900 s**). Expired / tampered / wrong-key / `alg:none` / garbage -> **401** `UNAUTHORIZED`. |
| Basic email:PAT | `Authorization: Basic base64(email:fr_...)` | Only a PAT is accepted as the password (the account password is rejected). Revoked/expired/unknown/other-user's PAT -> 401. A PAT is `fr_` + 43 URL-safe base64 chars; `tokenPrefix` = first 10 chars; stored hashed (bcrypt-like), `lastUsedAt` updated on use. |
| none | - | Only `POST /api/auth/register`, `/login`, `/refresh` (and CORS preflight `OPTIONS /**`). |

* No credentials / bad credentials on any other route: **401**, v1 error body `{"success":false,"errorCode":"UNAUTHORIZED","message":"Unauthorized","path":…,"timestamp":…}`
  - this is also the answer for `/api/v2/**` (v2 error shape is *not* used for 401, clients must branch on the status).
  Failed Basic auth carries `WWW-Authenticate: Basic realm="Realm"`.
* `GET /api/auth/self` with a PAT returns `tokenId` = the PAT id; with a JWT `tokenId` is `null`. Token CRUD
  endpoints (`/api/auth/tokens*`) work with either mode.
* Refresh tokens: opaque URL-safe string (43 chars), single use (rotation), valid ~7 days.
* Emails are **case sensitive** (`A@x.io` and `a@x.io` are different accounts).

### Permission resolution (`PermissionService`)

For a repository: 404 `REPOSITORY_NOT_FOUND` first if the key does not exist (before any permission check).
Then, for the caller:

1. **PAT caller**: if the token has a *token permission* row for this repo -> those flags (`source: TOKEN_OVERRIDE`);
   else if the caller owns the repo -> full rights (`OWNER`); else **v1: 401 `TOKEN_PERMISSION_REQUIRED`**
   (`Token permissions required for repository: <key>`), **v2: 403 `permission_denied`**.
2. **JWT caller**: owner -> full rights (`OWNER`); else a repo permission row for the user (`USER_REPO`); else
   403 `PERMISSION_DENIED` ("No permissions configured for this user on repository: <key>").

Flags: `canRead canPull canPush canCreateBranch canDeleteBranch canMerge canCreateTag canDeleteTag canManageRepo canBypassTaskPolicy`.
A token permission can never grant a flag the user lacks (400 `INVALID_ARGUMENT` "Cannot grant canX without permission").
Denied flag -> 403 `PERMISSION_DENIED`.

Which flag each endpoint needs is in the inventory below ("Perm").

## 3. Error shapes

### v1 shape (everything except `/api/v2/**` controller errors)

```json
{"success": false, "errorCode": "BRANCH_NOT_FOUND", "message": "Branch not found: nope",
 "path": "/api/repositories/r1/branches/nope", "timestamp": "2026-11-22T19:59:43.200363Z"}
```

Exact key set: `success, errorCode, message, path, timestamp`. Merge conflicts add `conflicts` (array, shape of
`MergeAnalysis.conflicts[]`).

| Status | errorCode | When |
|---|---|---|
| 400 | `VALIDATION_ERROR` | bean validation: `message` = `"Validation failed: field: msg, field: msg"` (also bad `{repoKey}` pattern: `repoKey: Invalid repository key`) |
| 400 | `INVALID_ARGUMENT` | all service-level argument errors (bad branch/ref/path/commit id, unknown mode, unknown user, `Token not found`, PR state errors, unknown branch in PR creation, unknown `status` filter ...) |
| 401 | `UNAUTHORIZED` | missing/invalid credentials (path may be `/error` for Basic failures, quirk Q12) |
| 401 | `INVALID_CREDENTIALS` | login/register(duplicate email)/refresh failures; message always `Invalid email or password` |
| 401 | `TOKEN_PERMISSION_REQUIRED` | PAT of a non-owner without token permissions |
| 403 | `PERMISSION_DENIED` | missing flag / no permission row; messages as in the code (`Read access denied for repository: k`, `Push access denied …`, `Manage access denied …`, `User does not have permission to create/delete/merge branches`, `Default branch is protected while release mode is enabled`) |
| 404 | `REPOSITORY_NOT_FOUND`, `BRANCH_NOT_FOUND`, `COMMIT_NOT_FOUND`, `REF_NOT_FOUND` (unknown ref), `FILE_NOT_FOUND`, `PULL_REQUEST_NOT_FOUND`, `RELEASE_NOT_FOUND` | |
| 409 | `NON_FAST_FORWARD` (v1 push), `BRANCH_ALREADY_EXISTS`, `BRANCH_OPERATION_FAILED` (delete default branch, branch has no commits, merge/analyze of empty branches, compare of empty branch), `MERGE_CONFLICT` | |
| 429 | `RATE_LIMIT_EXCEEDED` | intended answer of the auth rate limiter; see 6.2 and quirk Q11 |
| 500 | `RUNTIME_ERROR` / `INTERNAL_ERROR` | unhandled server errors |

### v2 shape (errors raised inside `ProtocolV2Controller`)

`Content-Type: application/json`, keys `error`, `message` plus per-error extras (never `success`/`errorCode`):

| Status | `error` | extras | When |
|---|---|---|---|
| 400 | `invalid_request` | - | malformed JSON, missing body, bad blob/commit id, `hashes`/`ids`/`wants` missing, > 10 000 entries, empty `wants`, `limit < 1`, bad `{repoKey}` pattern, bad `newHead`/`expectedHead` |
| 400 | `invalid_branch` | - | push branch violates the branch-name rules (or is missing/empty) |
| 400 | `unsupported_versioning_mode` | - | repo mode cannot push |
| 403 | `permission_denied` | - | also for a PAT without token permissions; release-mode default-branch protection |
| 404 | `repository_not_found` | - | |
| 404 | `object_not_found` | `missing:[blobIds]` | download of unknown blobs |
| 404 | `commit_not_found` | `missing:[commitIds]` | `wants` id unknown |
| 409 | `non_fast_forward` | `currentHead` (id or `null` when the branch does not exist) | stale `expectedHead`, `newHead` not on server/in batch, `expectedHead` not an ancestor of `newHead` |
| 422 | `corrupt_pack` | `reason` in `bad_magic, truncated, hash_mismatch, object_too_large, trailing_bytes, bad_compression` | upload |
| 422 | `invalid_commit` | `commit` (omitted when the id itself is missing) | empty/ill-formed id, duplicate id in batch, bad parent/mergeParent id, message > 2000 chars or containing NUL, timestamp > 64, authorUid > 255, branch blank or > 255, blank blob id in `files` |
| 422 | `invalid_path` | `commit`, `path` | file path violates the path rules |
| 422 | `missing_objects` | `missing:[blobIds]` sorted | referenced blob not on server |
| 422 | `missing_parents` | `missing:[commitIds]` | parent neither on server nor **earlier** in the batch |
| 429 | `too_many_concurrent_uploads` | - | more than 8 simultaneous uploads for one user (across all repos) |
| 500 | `storage_error` (+`missing`), `internal_error` | | |

Check order of `/push`: 400 branch/ids -> 403 protection -> 409 stale head -> 422 invalid_commit/invalid_path ->
422 missing_objects -> 422 missing_parents -> 409 newHead unknown / not descendant. Nothing is stored on any error.

## 4. Endpoint inventory

Legend: **Auth** J = JWT, B = Basic PAT, both unless stated. **Perm** = required repository permission
(`read`, `push`, `manage` = canManageRepo, `merge`, `createBranch`, `deleteBranch`; "-" = authenticated only).
`{*x}` = catch-all path variable: captures the rest of the path **including slashes** (leading `/` stripped).
Literal sibling routes win over the catch-all (e.g. `/branches/merge/analyze`, `/branches/switch`).
Percent-encoded slashes (`%2F`) are rejected by the HTTP layer (400, not a JSON body).

### 4.1 Auth - `/api/auth`

| # | Method & path | Auth | Request | Success | Errors |
|---|---|---|---|---|---|
| 1 | `POST /register` | none | `{email,password,displayName?}` email valid <=255; password 6..255; displayName <=255 | 200 LoginResponse | 400 VALIDATION_ERROR; 401 INVALID_CREDENTIALS (duplicate email); 429 |
| 2 | `POST /login` | none | `{email,password}` | 200 LoginResponse | 400 VALIDATION_ERROR; 401 INVALID_CREDENTIALS; 429 |
| 3 | `POST /refresh` | none | `{refreshToken}` | 200 LoginResponse (rotated) | 401 INVALID_CREDENTIALS; 429 (missing field: Q3) |
| 4 | `GET /self` | J/B | - | 200 Self | 401 |
| 5 | `POST /tokens` | J/B | `{tokenName,expiresInDays?}` (name required non-blank; no size validation here) | 200 TokenResponse (`rawToken` only here) | 400 INVALID_ARGUMENT ("Token name cannot be empty") |
| 6 | `GET /tokens` | J/B | - | 200 [TokenSummary], newest first | |
| 7 | `DELETE /tokens/{tokenId}` | J/B | - | 204, idempotent | 400 INVALID_ARGUMENT "Token not found" (also for another user's token) |
| 8 | `GET /tokens/{tokenId}/permissions` | J/B | - | 200 [TokenPermission] | 400 INVALID_ARGUMENT (foreign/unknown token) |
| 9 | `PUT /tokens/{tokenId}/permissions/{repoKey}` | J/B | all 10 flags (non-null) | 200 TokenPermission (upsert) | 400 VALIDATION_ERROR (missing flag; message lists every null field), 400 INVALID_ARGUMENT (foreign token; flag exceeds user's own), 404 REPOSITORY_NOT_FOUND, 403 |
| 10 | `DELETE /tokens/{tokenId}/permissions/{repoKey}` | J/B | - | 204, idempotent | 400 INVALID_ARGUMENT |

### 4.2 Repositories - `/api/repositories`

| # | Method & path | Perm | Request | Success | Notes |
|---|---|---|---|---|---|
| 11 | `GET /` | - | - | 200 [RepositoryInfo] | owned + any repo with a permission row for the user |
| 12 | `POST /` | - | `{name, versioningMode:"project"\|"object", description?<=500, privateRepo?=true, defaultBranch?="main" (1..50, [a-zA-Z0-9_/-]), releaseEnabled?=false}` | **201** RepositoryCreated | `versioningMode` required (missing -> 400 INVALID_ARGUMENT "Unknown versioning mode: null"; wrong case -> 400 VALIDATION_ERROR); `object` -> 400 INVALID_ARGUMENT "not available yet"; duplicate slug -> Q6 |
| 13 | `GET /{repoKey}/info` | read | - | 200 RepositoryInfo | |
| 14 | `GET /{repoKey}/settings` | manage | - | 200 Settings | |
| 15 | `PUT /{repoKey}/settings` | manage | any of `releaseEnabled,taskRequired,autoIncrement,enforceSemanticVersioning` | 200 Settings | changing `releaseEnabled` **deletes all releases** |
| 16 | `PUT /{repoKey}` | manage | `{name?,description?,versioningMode?,defaultBranch?,privateRepo?}` same validation as create | 200 RepositoryInfo | key never changes; `defaultBranch` may name a branch that does not exist yet |
| 17 | `DELETE /{repoKey}` | manage | - | 204 | removes commits, blobs, branches, PRs, releases, permissions |
| 18 | `POST /{repoKey}/handshake` | any row (no read needed) | - | 200 Handshake | caller with an all-false row gets 200 with all-false permissions; no row -> 403 |
| 19 | `GET /{repoKey}/refs` | read | - | 200 Refs | |
| 20 | `GET /{repoKey}/tree?ref=&path=` | read | `ref` branch or commit id (default: default branch); `path` default `""` | 200 Tree | bad ref syntax 400, unknown ref 404 REF_NOT_FOUND, bad path 400; unknown path -> empty `entries`; path to a file -> that single FILE entry |
| 21 | `GET /{repoKey}/commits/{commitHash}` | read | - | 200 CommitSnapshot (with `fileEntries`) | 400 bad id, 404 COMMIT_NOT_FOUND |
| 22 | `GET /{repoKey}/commits?branch=main&limit=100&fromCommit=` | read | - | 200 CommitHistory | newest first following `parent` only; `fromCommit` inclusive; unknown/empty branch -> 400 INVALID_ARGUMENT |
| 23 | `POST /{repoKey}/objects/batch` | read | `{hashes:[…]}` | 200 `{objects:{hash:base64}}` | unknown/invalid hashes silently omitted; missing `hashes`: Q3 |
| 24 | `POST /{repoKey}/tokens/cli` | any row | `{tokenName (3..100, validated), expiresInDays?(1..3650)}` | 200 CliToken | creates a user PAT |
| 25 | `GET /{repoKey}/tokens/permissions` | any row | - | 200 Permissions | |
| 26 | `GET /{repoKey}/permissions/effective` | any row | - | 200 EffectivePermission | |
| 27 | `GET /{repoKey}/permissions` | manage | - | 200 [RepoPermission] | owner first (`owner:true`, all flags true) |
| 28 | `PUT /{repoKey}/permissions` | manage | `{userEmail? \| userUid?, 10 flags (non-null)}` | 200 RepoPermission | neither id -> 400 INVALID_ARGUMENT "userEmail or userUid is required"; unknown user -> 400 "User not found"; email wins over uid |
| 29 | `DELETE /{repoKey}/permissions?userEmail=&userUid=` | manage | - | 204, idempotent | same 400s as PUT |
| 30 | `GET /{repoKey}/blobs/{hash}` | read | - | 200 raw bytes, `Content-Type: application/octet-stream`, `Content-Length` | bad hash 400 INVALID_ARGUMENT (checked **before** permissions); unknown blob: Q1 |

### 4.3 v1 push - `POST /api/repositories/{repoKey}/push` (#31)

Perm: `push`. Request `PushRequest`:

```json
{"branch": "main", "baseCommitId": null,
 "newCommit": {"id": "…", "parent": null, "mergeParent": null, "authorUid": null, "branch": "main",
               "message": "m", "timestamp": "2026-01-01T00:00:00.000Z", "files": {"a.txt": "<blobId>"}},
 "blobs": {"<blobId>": "<base64 content>"}}
```

`newCommit` aliases accepted: `parentCommitId` for `parent`, `mergeParentCommitId` for `mergeParent`; `fileEntries` ignored.
Response 200 `{"branch","newHeadCommitId","fastForward":true}`.

Rules (in order): 403 if release mode is on and `branch` == default branch; `branch` required & valid (400);
`newCommit` and `newCommit.id` required (400); every path in `files` valid (400 `Invalid path '<p>': <reason>`);
the branch row is locked; `baseCommitId` null/blank requires the branch to not exist (or have no head), otherwise it must equal
the current head -> else **409 `NON_FAST_FORWARD`** (message `Push rejected for branch 'b': expected head <…> but remote is at <…>. …`);
every blob key must be 64-lowercase-hex and the decoded content must hash to the key (400 INVALID_ARGUMENT);
blobs referenced by `files` but absent from `blobs` are **not** checked (accepted, unless GC is enabled);
commit stored (merge parent kept), branch head moved. No timestamp -> server fills one.

### 4.4 Protocol v2 - `/api/v2/repositories/{repoKey}` (auth B or J; error shape v2, 401 is v1-shaped)

| # | Method & path | Perm | Request | Success |
|---|---|---|---|---|
| 32 | `GET /refs` | read | - | 200 `{"branches":{name:commitId},"defaultBranch":"main"}`; only branches with a head; key order irrelevant |
| 33 | `POST /objects/missing` | read | `{"hashes":[64hex…]}` (<=10 000, required) | 200 `{"missing":[…]}` subset, request order, de-duplicated |
| 34 | `POST /objects/upload` | **push** | body = zstd frame of a pack (`Content-Type: application/x-fullrepo-pack`; chunked or sized) | 200 `{"stored":N,"alreadyPresent":M}` (`stored+alreadyPresent` = object count, duplicates inside the pack count once as stored) |
| 35 | `POST /objects/download` | read | `{"hashes":[…]}` | 200 `Content-Type: application/x-fullrepo-pack`, zstd frame; objects in request order, each id once; empty list -> valid empty pack; any unknown -> 404 `object_not_found` |
| 36 | `POST /commits/missing` | read | `{"ids":[…]}` | 200 `{"missing":[…]}` |
| 37 | `POST /commits/fetch` | read | `{"wants":[id…] (non-empty),"haves":[id…]?,"limit":N?>=1}` | 200 `application/json;charset=UTF-8` `{"commits":[Commit…],"truncated":bool}` |
| 38 | `POST /push` | **push** | `{"branch","expectedHead":id\|null\|"","newHead":id,"commits":[Commit…]}` | 200 `{"branch","oldHead":id\|null,"newHead"}` |

**Pack** (DESIGN 6.1): one zstd frame (concatenated frames accepted, nothing after) whose content is
`"CVP1" | count u32be | count x (sha256 32 raw bytes | len u64be | data)`. The receiver verifies every hash and the exact
count; trailing bytes, truncation, bad magic, length > 2 GiB -> 422 `corrupt_pack`; **nothing** from a bad pack becomes
visible. Reason for a cut-off zstd frame may be `truncated` or `bad_compression`.

**Commit JSON** (fetch responses and push requests): keys `id, parent, mergeParent, message, timestamp, authorUid, branch, files`
(all present, nulls written, `files` = path -> blobId). Requests also accept `parentCommitId`/`mergeParentCommitId` aliases.

**Fetch semantics**: commits reachable from `wants` (via `parent` and `mergeParent`) minus those reachable from `haves`;
ancestors strictly before descendants (DFS post-order from `wants` in request order, `parent` before `mergeParent`);
unknown `haves` ignored; with `limit` the first `limit` commits of that order are returned and `truncated:true`
(always closed under ancestry; the client adds them to `haves` and repeats). Validation happens before the body is opened.

**Push semantics**: `expectedHead` null/blank means "branch must not exist"; `newHead == expectedHead` is an accepted no-op;
commits already on the server are skipped (idempotent), a commit with `branch:null` is stored with the pushed branch;
pushes to one repository are serialised (concurrent pushes to the same head: exactly one 200, the rest 409).
Default-branch protection (release mode) -> 403 `permission_denied`. Uploads: at most 8 concurrent per user.

### 4.5 Branches - `/api/repositories/{repoKey}/branches`

| # | Method & path | Perm | Request | Success |
|---|---|---|---|---|
| 39 | `GET /` | read | - | 200 BranchList (branch order unspecified) |
| 40 | `GET /{*branchName}` | read | - | 200 Branch; 404 BRANCH_NOT_FOUND; 400 bad name |
| 41 | `POST /` | createBranch | `{branchName (1..255), fromBranch?, fromCommitId?}` | **201** BranchOperation; start = `fromBranch` head, else `fromCommitId` (must exist, else 400), else default-branch head (null in an empty repo); 409 BRANCH_ALREADY_EXISTS; 404 BRANCH_NOT_FOUND for unknown `fromBranch` |
| 42 | `DELETE /{*branchName}?force=false` | deleteBranch | - | 200 BranchOperation (ahead/behind null); 409 BRANCH_OPERATION_FAILED for the default branch; 404 |
| 43 | `POST /switch` | read (+createBranch when creating) | `{branchName, createIfNotExists?=false, fromCommitId?}` | 200 BranchOperation with `current:true` |
| 44 | `GET /merge/analyze?sourceBranch=&targetBranch=` | read | target default = default branch | 200 MergeAnalysis; 404; 409 BRANCH_OPERATION_FAILED if a branch has no commits |
| 45 | `POST /merge` | merge | `{sourceBranch, targetBranch?, message?<=500, strategy?:"fast-forward"\|"no-ff"\|"squash" (default no-ff), autoResolve?=false}` | 200 BranchOperation |

Merge behaviour: source already an ancestor of (or equal to) target -> 200 `"Already up-to-date"` (details
`"Source is already contained in target"`, nothing changes). `fast-forward` strategy and a fast-forward possible -> target head =
source head, message `"Fast-forward merge completed successfully"`, details `"Fast-forwarded from <old> to <new>"`.
Otherwise a merge commit is created: id = UUID without dashes (32 hex), `parent` = target head, `mergeParent` = source head,
`authorUid` = caller, `branch` = target, timestamp ms-Z, message = request message or `Merge branch 'S' into 'T'`,
message `"Merge completed successfully"`, details `"Merged N file(s). Merge commit: <id>"`. Content = per-file three-way rules
(DESIGN 5.3) with line-level merging; conflicts and no `autoResolve` -> **409 `MERGE_CONFLICT`** with the full `conflicts` list and
nothing changed; with `autoResolve:true` the merge completes (target side wins conflicting files). `squash` behaves like `no-ff`.

### 4.5a AI Hub extensions (Rust server only; tests: `tests/ai_hub.rs`)

Additive; the shapes above are unchanged.

| Endpoint | Perm | Request | Success / errors |
|---|---|---|---|
| `POST /branches` | createBranch | `{name\|branchName, from?}`; `from` = any ref (branch, tag, commit id); precedence `fromBranch` > `fromCommitId` > `from` > default-branch head | 201 BranchOperation (as #41); unknown `from` 404 `REF_NOT_FOUND`; branch without commits 409 `BRANCH_OPERATION_FAILED` |
| `POST /commits` | push | `{branch, expectedParentCommit\|expected_parent_commit (null/absent = branch must be empty), message (<=10000), author? (stored as authorUid, default caller uid), changes:[{path, action:"upsert"\|"delete", content (base64, upsert only)}]}` (1..5000 changes, unique valid paths) | **201** `{id, parent, branch, message, authorUid, timestamp, headCommitId, fileCount, changes:[{path,action,blobHash}]}`. 409 `BRANCH_HEAD_MISMATCH` + extra keys `currentHead`, `expectedParentCommit`; 404 `BRANCH_NOT_FOUND` (branch must exist); 400 `VALIDATION_ERROR` (shape) / `INVALID_ARGUMENT` (bad/duplicate path, delete of a missing file, commit with no net change); 403 release-mode default-branch protection. Atomic: one transaction under the repository lock. Commit id = UUID without dashes. |
| `POST /branches/merge`, `POST /pull-requests/{id}/merge` | merge | `strategy` additionally accepts `merge` (= `no-ff`) and `rebase`; `dryRun?=false` | `rebase`: if source is a descendant of target, fast-forward; otherwise the first-parent commits of source that are not in target are replayed oldest first as new linear commits on target (three-way per commit, same message/author, new ids, `mergeParent` null; empty replays skipped; merge commits are flattened), source branch untouched, message `"Rebase merge completed successfully"`, details `"Replayed N commit(s) onto <old target head>"`. Conflict -> 409 `MERGE_CONFLICT` with `conflicts:[{filePath, conflictType, ...}]` (+ `conflictingCommit` for rebase), nothing written. `dryRun:true` runs the merge in a transaction and rolls it back: 200 `{dryRun:true, mergeable:bool, conflicts:[...], result:<normal response>\|null}`, a PR stays OPEN. |
| `GET /content/{*path}?ref=` | read | (already existed, see #55) single file at a ref | |

### 4.6 Compare, history, blame, content (perm `read`)

| # | Method & path | Success |
|---|---|---|
| 46 | `GET /{repoKey}/compare/{*spec}?patch=false&ignoreWhitespace=false` where spec = `<base>...<head>` (either side may contain `/`) | 200 Diff |
| 47 | `GET /{repoKey}/commits/{commitId}/diff?patch=&ignoreWhitespace=` | 200 Diff vs `parent`; root commit: `baseCommitId:null`, `baseCommitMessage:"(empty)"`, all files ADDED |
| 48 | `GET /{repoKey}/compare?base=&head=&patch=&ignoreWhitespace=` | 200 Diff (always unambiguous) |
| 49 | `GET /{repoKey}/history/{*filePath}?branch=&limit=` | 200 FileHistory (default branch, limit 100) |
| 50 | `GET /{repoKey}/history?path=&branch=&limit=100` | same |
| 51 | `GET /{repoKey}/files/{filePath}/history?branch=&limit=` | same, **single path segment only** (nested paths 500, Q4) |
| 52 | `GET /{repoKey}/blame/{*filePath}?commit=` | 200 Blame (`commit` = commit id or branch, default branch) |
| 53 | `GET /{repoKey}/blame?path=&commit=` | same |
| 54 | `GET /{repoKey}/files/{filePath}/blame?commit=` | same, single segment |
| 55 | `GET /{repoKey}/content/{*filePath}?ref=` | 200 raw bytes, `Content-Type: application/octet-stream`, headers `X-Fullrepo-Commit: <commitId>` and `X-Fullrepo-Blob: <blobId>` |

Compare spec splitting: every split at a `...` whose both sides are syntactically valid refs is a candidate; exactly one -> used;
several -> the single one whose both sides exist; else 400 ("Ambiguous compare spec"). No `...` -> 400
`Invalid compare spec '<s>': expected <base>...<head>`. Refs resolve commit id first, then branch. Errors: malformed ref 400
`INVALID_ARGUMENT`; unknown ref 404 `REF_NOT_FOUND`; a branch without commits 409 `BRANCH_OPERATION_FAILED`.
`FileDiff.changeType` is `ADDED|MODIFIED|DELETED` (`RENAMED`/`COPIED` exist in the enum, never produced). Files sorted by path.
Without `patch`, `linesAdded/linesDeleted/totalChanges` are filled only for ADDED/DELETED text files (null for MODIFIED);
with `patch=true` they are filled for text files and `patch` holds a unified-style body (lines prefixed ` `, `+`, `-`, no hunk header).
`binary:true` when the content has a NUL in its first 8000 bytes (patch/lines null); for ADDED/DELETED without `patch` binary
is decided by content type or extension (so `.rs`, `.bin` ... may be reported binary - clients must not rely on it).
History errors: 400 bad path/branch; 404 `BRANCH_NOT_FOUND`; 404 `FILE_NOT_FOUND` (file neither in head nor in history); 409 branch without commits.
Blame: every line is attributed to the requested commit (`age:0`); `totalLines` counts `content.split("\n", -1)`, i.e. one more
than the number of lines when the file ends with a newline (Q9); binary -> `binary:true, lines:[], totalLines:0`;
errors 404 `FILE_NOT_FOUND`, 404 `REF_NOT_FOUND`, 400. Content: 404 `FILE_NOT_FOUND` / `REF_NOT_FOUND`, 400 bad path/ref.

### 4.7 Pull requests - `/api/repositories/{repoKey}/pull-requests`

Perm: everything needs `read` except merge which needs `merge`. A PR id of another repository -> 404 `PULL_REQUEST_NOT_FOUND`.

| # | Method & path | Request | Success |
|---|---|---|---|
| 56 | `POST /` | `{title (required, <=200, trimmed), description?<=4000, sourceBranch (required), targetBranch? (default branch)}` | **201** PullRequest `status:"OPEN"`; 400 INVALID_ARGUMENT: same branch, unknown source/target, an OPEN PR already exists for the pair |
| 57 | `GET /?status=` | `status` case-insensitive `OPEN|CLOSED|MERGED`, blank = all | 200 `{pullRequests:[…],totalCount}` newest first; bad status 400 INVALID_ARGUMENT |
| 58 | `GET /{prId}` | | 200 PullRequest |
| 59 | `PUT /{prId}` | `{title?,description?,targetBranch?}` | 200; only OPEN PRs (else 400); target must exist and differ from source |
| 60 | `POST /{prId}/close` | | 200 `CLOSED`, `closedAt` set; idempotent; MERGED -> 400 |
| 61 | `POST /{prId}/reopen` | | 200 `OPEN`, `closedAt:null`; only CLOSED (else 400) |
| 62 | `POST /{prId}/merge` | optional body `{message?,strategy?,autoResolve?}` | 200 `MERGED`, `mergeCommitId` = target head after the merge, `mergedBy` = email, `mergedAt`, `targetHeadCommitId` refreshed; only OPEN (else 400); conflicts -> 409 `MERGE_CONFLICT`, PR stays OPEN |
| 63 | `GET /{prId}/analysis` | | 200 MergeAnalysis (same as branches/merge/analyze for the PR's branches) |

### 4.8 Releases - `/api/repositories/{repoKey}/releases`

| # | Method & path | Request | Success |
|---|---|---|---|
| 64 | `GET /` | | 200 [Release] newest first |
| 65 | `GET /latest` | | 200 Release; 404 `RELEASE_NOT_FOUND` ("No releases found for repository: k") |
| 66 | `GET /{version}` | | 200 Release; 404 `RELEASE_NOT_FOUND` ("Release not found: v") |
| 67 | `GET /recommend?jiraIssues=A-1,B-2` | | 200 Recommend |
| 68 | `POST /` | `{version?, versionType?:"MAJOR\|MINOR\|PATCH", message?, jiraIssueKeys?:[…]}` | 200 (not 201) Release |

Create: requires release mode (else 400 INVALID_ARGUMENT "Release is disabled for this repository") and a commit on the default branch
(else 400 "…default branch has no commits"). Version = `version.trim()` if given, else latest version bumped by `versionType`
(`MINOR` when absent; start from `0.0.0`). `snapshotCommitId` = default-branch head, `createdBy` = caller email, each issue key becomes a task
`{jiraIssueKey, jiraIssueType:"Story", versionType:"MINOR"}`. Recommend: current = latest version or `0.0.0`; `breakdown` =
`{MAJOR:0, MINOR:<number of issues>, PATCH:0}`; type MINOR if issues else PATCH; reason `"<n> new feature(s) added"` / `"0 bug fix(es)"`.
Disabling release mode deletes all releases; while it is on, pushes to the default branch are 403 (v1 `PERMISSION_DENIED`, v2 `permission_denied`)
and the default branch advances only through merges.

### 4.9 Task integrations - `/api/v1/task-integrations` (not covered by tests, not used by the CLI)

`POST /`, `GET /`, `GET /{id}`, `PUT /{id}`, `DELETE /{id}`, `POST /{id}/fetch-tasks` (6 endpoints; JIRA/HTTP task-source configuration;
JWT/Basic authenticated, no repository scoping). A replacement may omit them.

## 5. Response shapes (exact key sets)

```
LoginResponse     {accessToken, refreshToken, email, userUid}
Self              {userId:int, userUid, email, tokenId:int|null}
TokenResponse     {id, tokenName, rawToken, tokenPrefix, expiresAt:LDT|null, createdAt:LDT, lastUsedAt:LDT|null, revoked:bool}
TokenSummary      {id, tokenName, tokenPrefix, expiresAt, createdAt, lastUsedAt, revoked}            (no rawToken)
TokenPermission   {repoKey, canRead, canPull, canPush, canCreateBranch, canDeleteBranch, canMerge, canCreateTag, canDeleteTag, canManageRepo, canBypassTaskPolicy}
Permissions       {canRead … canBypassTaskPolicy}                                                    (the 10 flags)
RepoPermission    {repoKey, userUid, userEmail, owner:bool, <10 flags>}
EffectivePerm.    {source:"OWNER"|"USER_REPO"|"TOKEN_OVERRIDE", tokenId:int|null, permissions:Permissions}
CliToken          {repoKey, token:TokenResponse, permissions:Permissions}
RepositoryInfo    {id, key, name, description|null, privateRepo, versioningMode:"PROJECT", defaultBranch, releaseEnabled, ownerUid, createdAt:LDT, updatedAt:LDT|null}
RepositoryCreated {id, key, name, description|null, privateRepo, versioningMode, defaultBranch, releaseEnabled, ownerUid, createdAt}   (no updatedAt)
Settings          {releaseEnabled, taskRequired, autoIncrement, enforceSemanticVersioning}   defaults false,false,true,true
Handshake         {success:true, user:{id, userUid, email}, repository:{id, repoKey, name, description|null, privateRepo, versioningMode, defaultBranch}, permissions:Permissions}
Refs (v1)         {defaultBranch, branches:{name:commitId}}
Refs (v2)         {branches:{name:commitId}, defaultBranch}
CommitSnapshot    {id, parent|null, mergeParent|null, authorUid|null, branch|null, message|null, timestamp|null, files:{path:blobId}, fileEntries:[{path, blobHash, url}]|null}
                  fileEntries only on GET /commits/{id} (sorted by path, url = "/api/repositories/{key}/blobs/{blobId}"); null in history lists
CommitHistory     {commits:[CommitSnapshot], hasMore:bool}
Batch             {objects:{blobId:base64}}
Tree              {repoKey, ref, commitId|null, path, entries:[{name, path, type:"DIR"|"FILE", blobHash|null, url|null}]}   dirs first, then files, each case-insensitively by name
PushResult (v1)   {branch, newHeadCommitId, fastForward}
Commit (v2)       {id, parent, mergeParent, message, timestamp, authorUid, branch, files}
Branch            {branchName, headCommitId|null, default:bool, current:bool, updatedAt:LDT|null, commitsAhead:int|null, commitsBehind:int|null}
                  ahead/behind relative to the default branch; null for the default branch itself, for deleted branches and branches without head
BranchList        {branches:[Branch], defaultBranch, currentBranch:null, totalCount}
BranchOperation   {success, message, branch:Branch, details|null}
MergeAnalysis     {canAutoMerge, canFastForward, mergeBase|null, commitsAhead, commitsBehind,
                   conflicts:[{filePath, baseBlob|null, targetBlob|null, sourceBlob|null, conflictType, description}],
                   filesChangedInSource, filesChangedInTarget, summary}
                  conflictType in MODIFIED_MODIFIED | DELETED_MODIFIED | MODIFIED_DELETED | ADDED_ADDED
                  ahead = commits source has that target lacks, behind = the reverse; summary is human text
Diff              {baseCommitId|null, headCommitId, baseCommitMessage|null, headCommitMessage|null, files:[FileDiff],
                   stats:{filesChanged, filesAdded, filesModified, filesDeleted, totalLinesAdded, totalLinesDeleted, totalChanges}, identical}
FileDiff          {oldPath|null, newPath|null, changeType, oldBlobHash|null, newBlobHash|null, linesAdded|null, linesDeleted|null, totalChanges|null, patch|null, binary}
FileHistory       {filePath, repoKey, totalCommits, commits:[{commitId, message, author:"Unknown", timestamp, branch, changeType, oldPath, newPath, blobHash, linesAdded|null, linesDeleted|null, createdAt:LDT}], exists, currentBlobHash|null}
Blame             {filePath, repoKey, commitId, branch, totalLines, lines:[{lineNumber, commitId, commitMessage, author:"Unknown", timestamp, content, age}], binary, uniqueCommits, uniqueAuthors}
PullRequest       {id, title, description|null, status:"OPEN"|"CLOSED"|"MERGED", sourceBranch, targetBranch, sourceHeadCommitId|null, targetHeadCommitId|null,
                   mergeCommitId|null, createdBy:email, mergedBy:email|null, createdAt, updatedAt, closedAt|null, mergedAt|null}
PullRequestList   {pullRequests:[PullRequest], totalCount}
Release           {id, version, versionType|null, message|null, snapshotCommitId, createdBy:email|null, createdAt, tasks:[{jiraIssueKey, jiraIssueType, versionType}]}
Recommend         {currentVersion, recommendedVersion, versionType, reason, breakdown:{MAJOR,MINOR,PATCH:int}}
v2: Missing {missing:[…]}   Upload {stored, alreadyPresent}   Push {branch, oldHead|null, newHead}   Fetch {commits:[Commit], truncated}
```

`LDT` = LocalDateTime (section 1). Commit `timestamp`s are free-form strings (ms-Z when produced by the server or a v2 client).

## 6. Cross-cutting behaviour

### 6.1 Security headers (every response, including 401/403/404/500 and binary bodies)

```
X-Content-Type-Options: nosniff
X-Frame-Options: DENY
X-XSS-Protection: 1; mode=block
Content-Security-Policy: default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'
Referrer-Policy: strict-origin-when-cross-origin
Permissions-Policy: geolocation=(), microphone=(), camera=(), payment=(), usb=(), magnetometer=(), gyroscope=(), accelerometer=()
Cache-Control: no-store, no-cache, must-revalidate, private
Pragma: no-cache
```
(HSTS is not sent.) Tests assert nosniff, DENY, `1; mode=block`, CSP prefix and `frame-ancestors 'none'`, referrer policy, `geolocation=()`, cache-control and pragma exactly.

### 6.2 Rate limiting (per client IP, in-memory token buckets, only these three routes)

| Route | Budget | Refill |
|---|---|---|
| `POST /api/auth/login` | 5 | 5 per minute |
| `POST /api/auth/register` | 3 | 3 per hour |
| `POST /api/auth/refresh` | 10 | 10 per minute |

Every call counts (success or not, before body validation). **Client IP** = first entry of `X-Forwarded-For` (comma-split, trimmed),
else `X-Real-IP`, else the socket address. The test-suite relies on this: every register/login/refresh request carries a unique fake
`X-Forwarded-For`, otherwise a few tests would exhaust the budgets. A replacement **must** honour `X-Forwarded-For` the same way.
Intended exhausted answer: `429` v1 error shape with `errorCode: RATE_LIMIT_EXCEEDED`, `message: "Too many requests. Please try again later."`,
`path` = request URI. (The active tests only require "refused, status 401 or 429, no side effect".)

Protocol v2 upload admission: at most **8 concurrent uploads per authenticated user** (counted across repositories, released when the upload
finishes or fails); the 9th gets `429 too_many_concurrent_uploads`. Other users, other v2 endpoints and reads are unaffected.

### 6.3 CORS

Allowed origins (config `fullrepo.cors.allowed-origins`, default `http://localhost:3000,http://localhost:8080`), methods
`GET,POST,PUT,DELETE,PATCH,OPTIONS`, any request headers, `allow-credentials: true`, max-age 3600, exposed headers
`Authorization, Content-Type, X-Total-Count`. Preflight from an allowed origin -> 200 with `Access-Control-Allow-Origin: <origin>`,
`-Allow-Credentials: true`, `-Allow-Methods`, `-Max-Age: 3600`; from any other origin -> 403 (`Invalid CORS request`, plain text).
Actual requests from an allowed origin carry `Access-Control-Allow-Origin` and `-Allow-Credentials`, `-Expose-Headers`.

### 6.4 Request sanitisation (`/api/**`, query string and `User-Agent` only - not bodies)

Query parameter names/values and the User-Agent are matched against SQL-injection (`union select`, `or 1=1`, `drop table`, `--`, `#`, `/*` ...),
XSS (`<script`, `javascript:`, `on…=`, `<iframe` ...), path traversal (`../`, `..\`, `/etc/passwd`) and shell-metacharacter (`; & | ` $`, `$(…)`, `` `…` ``)
patterns. A hit rejects the request. Answer: 403 `SECURITY_VIOLATION` ("Request blocked by security policy"). Active tests require 401 or 403. Note the filter also rejects legitimate values containing `--` or `#` (e.g. branch `a--b`)
and any query value containing `&`, `;`, `|`, `$` or a backtick - replicating it is optional; no active test depends on false positives.

### 6.5 Concurrency / durability

Pushes (v1 and v2) lock the repository row, then the branch row: pushes to one repository serialise; two concurrent pushes of the same expected
head -> exactly one succeeds, the others 409. Concurrent creation of the same new branch -> one winner. Blob uploads are content-addressed and
idempotent; a failed pack stores nothing.

## 7. Known quirks

**Fixed** (regression tests in `tests/regressions.rs` / `tests/security.rs`):
unknown blob -> 404; missing query parameter / malformed or missing JSON body / missing `refreshToken` or `hashes` -> 400;
unknown route 404, wrong method 405, wrong media type 415 (v1 error shape, never 500); duplicate repository slug and duplicate
release version -> 409 (`REPOSITORY_ALREADY_EXISTS`, `RELEASE_ALREADY_EXISTS`); release endpoints enforce repository
permissions (read for GET, push for create) and answer 404 `REPOSITORY_NOT_FOUND` for unknown repositories; file history lists exactly
the commits that changed the file with correct ADDED/MODIFIED/DELETED; line counts ignore the trailing newline (`"a\nb\n"` -> 2,
also blame `totalLines`); sanitiser blocks -> 403 `SECURITY_VIOLATION`; exhausted login/register/refresh limits -> 429
`RATE_LIMIT_EXCEEDED`; failed Basic authentication reports the real request path. `/files/a/b/history` with slashes is
simply an unknown route (404).

Remaining quirks (tests pin only what is stable):

| # | Quirk |
|---|---|
| Q5 | `POST /api/auth/tokens` does not validate `tokenName` length/`expiresInDays` range (only blank is rejected); `/{repoKey}/tokens/cli` does. `expiresInDays` <= 0 means "never expires". (pinned loosely) |
| Q13 | `FileHistory.author` is always `"Unknown"`. |
| Q14 | `GET /api/repositories/{k}/branches` etc. never set `currentBranch` (always null). `Blame` attributes every line to the requested commit. |
| Q15 | v1 push does not verify that blobs referenced by `files` were uploaded (accepted with 200). v2 push does (422 `missing_objects`). |
| Q16 | Emails are case-sensitive; `User` lookups by email in permissions are exact. |
| Q17 | The very first request after server start-up has been seen to fail once with an empty 500 (`run.sh` sends a warm-up request). |

## 8. Running the tests

```
contract-tests/run.sh                         # start cli/target/release/fullrepo-server against fullrepo_contract, run, stop
SERVER_URL=http://127.0.0.1:9000 contract-tests/run.sh   # an already running server (nothing started or reset)
contract-tests/run.sh -- --test-threads=4 v2_ # extra args go to `cargo test --no-fail-fast`
```

Environment: `FULLREPO_BASE_URL` (required by the tests, set by `run.sh`; there is deliberately no default),
`FULLREPO_BLOB_DIR` (optional; the server's blob directory, currently informational). Test layout: `tests/common/mod.rs`
(client, user/repo factories, pack and commit builders, `assert_shape`), `auth.rs`, `repos.rs`, `v1_sync.rs`, `v2.rs`,
`branches.rs`, `ai_hub.rs`, `pulls.rs`, `releases.rs`, `diff_history.rs`, `security.rs`, `regressions.rs`.
Every test registers its own unique user and repository (`uniq()` ids), so tests run in parallel and repeatedly against the same database.

Server environment (used by `run.sh`): `FULLREPO_DATABASE_URL=postgres://fullrepo_user@localhost:55432/fullrepo_contract`,
`FULLREPO_SERVER_PORT=<free port>`, `FULLREPO_STORAGE_BASE_PATH=<temp dir>`.
PostgreSQL is the Docker container `fullrepo-test-pg` (`run.sh` starts it if absent); only the `public` schema of
`fullrepo_contract` is ever dropped.
