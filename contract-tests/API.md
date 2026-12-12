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

Identity comes from Keycloak (realm `iso`, issuer `https://auth.iso.com.az/realms/iso`); FullRepo keeps every
permission in its own database. `fullrepo_users.user_uid` is the Keycloak `sub`; the row is created on the first
authenticated request (JIT) and its email/name are refreshed from the token afterwards. There is no register,
password login or refresh endpoint.

| Mode | Header | Notes |
|---|---|---|
| Keycloak bearer | `Authorization: Bearer <access token>` | RS256, verified against the realm JWKS (cached; one refetch per unknown `kid`). `iss` must equal the configured issuer, `aud` must contain `fullrepo-api`, `exp`/`nbf` are checked (30 s leeway). The token needs the `email` claim. ID/logout tokens (`typ` other than `Bearer`) are refused. Invalid -> 401 `unauthorized`; no email -> 401 `email_required`; disabled account -> 401 `account_disabled`; email owned by another account -> 409 `email_conflict`. |
| Session cookie | `Cookie: fr_session=...` | Web login (BFF, section 2.1). State-changing requests (anything but GET/HEAD/OPTIONS) must also send an `X-Requested-With` header and, if the browser sends `Origin`, it must be this server's public origin or an allowed CORS origin; otherwise 403 `csrf_rejected`. |
| Basic email:token | `Authorization: Basic base64(email:fr_...)` | The password must be a personal access token or a repository task token (`fr_` + 43 URL-safe base64 chars). Revoked/expired/unknown -> 401. `tokenPrefix` = first 10 chars; tokens are stored hashed; `lastUsedAt` is updated on use. |
| PAT bearer | `Authorization: Bearer fr_...` | Looks up a personal or task token by prefix and verifies its hash. The same account, expiry, revocation and parent-token lineage checks apply as for Basic. |
| none | - | `GET /api/auth/config`, `GET /auth/login`, `/auth/callback`, `/auth/logout`, `POST /auth/backchannel-logout`, `/healthz` and CORS preflight. |

* Missing or bad credentials anywhere else: 401 `unauthorized`.
* `GET /api/auth/self` returns `tokenId` = the PAT or task token id when authenticating with either PAT mode (`null` otherwise) and `authMethod` (`bearer`, `session` or `pat`).
  `actorKind` and `agent` come from the PAT or task token. SSO bearers and sessions return `human` and `null`.
* Emails are case-insensitive (stored lower-case).
* **PATs are created only by SSO-authenticated callers** (bearer or session): `POST /api/auth/tokens` with a PAT -> 403 `sso_required`.
* **Platform admin**: `fullrepo_users.is_admin`. Seeded from `fullrepo.auth.bootstrap_admins` (emails; only when the IdP reports `email_verified`). Admins have full rights on every repository (`source: PLATFORM_ADMIN`) and list all repositories.
* **Email invitations**: granting access by `userEmail` to someone who never logged in (or whose email is not verified) stores a *pending invite* (response has `"pending": true`, `userUid: null`). It becomes a normal permission row on the first login whose token has `email_verified=true` for that email. Pending invites show up in `GET /permissions` with `pending: true` and are removed with `DELETE /permissions?userEmail=`.

### 2.1 Web login (BFF)

Server-side sessions in PostgreSQL; Keycloak tokens never reach the browser (the refresh token is encrypted with the master key).

| Endpoint | Behaviour |
|---|---|
| `GET /auth/login?return_to=/path` | 302 to the realm's authorization endpoint (code flow, PKCE S256, `state`, `nonce`). Sets the short-lived `fr_login` cookie. `return_to` must be a local path. |
| `GET /auth/callback?code&state` | Verifies `state` against the cookie, exchanges the code, validates the ID token (signature, `aud`=`fullrepo-web`, nonce), provisions the user, creates the session and 302s to `return_to`. Cookie `fr_session`: `HttpOnly; SameSite=Lax; Secure` (Secure unless `cookie-secure=false`), `Path=/`. Failures: 401 `login_failed`, 503 `identity_provider_unavailable`. |
| `GET\|POST /auth/logout` | Deletes the session, clears the cookie and 302s to the realm's RP-initiated logout (`id_token_hint`, `post_logout_redirect_uri`). |
| `POST /auth/backchannel-logout` | Form `logout_token=<JWT>` (signature, issuer, `aud`=`fullrepo-web`, back-channel logout event, no `nonce`). Deletes all sessions of the `sid` (or of the `sub` when absent). 200; invalid -> 400 `invalid_logout_token`. |

The access token is renewed transparently with the refresh token when it is about to expire; a refused refresh
(user logged out or disabled at the IdP) ends the session -> 401.

### Permission resolution

For a repository: 404 `repository_not_found` first if the key does not exist. Then:

1. **PAT caller**: token permission row for this repository -> those flags (`source: TOKEN_OVERRIDE`); else the
   owner -> full rights (`OWNER`); else 403 `permission_denied`.
2. **Bearer/session caller**: owner -> full rights (`OWNER`); platform admin -> full rights (`PLATFORM_ADMIN`); else the user's repository permission row (`USER_REPO`); else 403.

Task tokens use the override for their issuing repository and are limited by the owner's current permissions and
any ancestor overrides. They have no owner fallback and cannot use platform-wide or PAT management endpoints.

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
| 403 | `path_forbidden` | `paths:[…]` | a push, web commit, branch merge, or PR merge changes a read-only path |
| 403 | `forbidden` | - | task token issuance exceeds the caller's access, or task token management is denied |
| 403 | `permission_denied` | - | missing permission; default-branch protection in release mode |
| 403 | `cors_rejected` | - | request from an origin not in the CORS list |
| 404 | `token_not_found` | - | task token id does not exist in the requested repository |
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
| `GET /config` | - (no credentials) | 200 AuthConfig: what a client needs to start a login |
| `GET /self` | - | 200 Self |
| `POST /tokens` | `{tokenName (3..100), expiresInDays? (1..3650; absent = never expires), kind?=human, agent?}` | 200 TokenResponse (`rawToken` only here); SSO callers only (403 `sso_required` for a PAT) |
| `GET /tokens` | - | 200 [TokenSummary], newest first |
| `DELETE /tokens/{tokenId}` | - | 204, idempotent; another user's token -> 400. A PAT may revoke itself (`fr logout`) |
| `GET /tokens/{tokenId}/permissions` | - | 200 [TokenPermission] |
| `PUT /tokens/{tokenId}/permissions/{repoKey}` | all 10 flags | 200 TokenPermission (upsert) |
| `DELETE /tokens/{tokenId}/permissions/{repoKey}` | - | 204, idempotent |

Token `kind` is `human` or `ai`. An optional `agent` is allowed only for AI tokens. The server trims
the label and requires 1–100 characters without control characters. Responses return `agent: null` when absent.

### 4.1.1 Access report - `GET /api/me/access[?resource=repo:<key>]`

Implements `/me/access` of the shared ISO access contract (`contracts-shared/access/ACCESS.md`); the wire format is snake_case.
Without `resource`: platform scope (`roles` `user` or `platform_admin`; operations `repo.create`, and `platform.admin` for admins).
With `resource=repo:<key>`: the caller's role on that repository (`owner`, `platform_admin`, `member`, `token`), the allowed
operations (`repo.read`, `repo.pull`, `repo.push`, `repo.branch.create`, `repo.branch.delete`, `repo.merge`, `repo.tag.create`,
`repo.tag.delete`, `repo.manage`, `repo.task_policy.bypass`) and per-operation `sources`. A caller without any grant gets
200 with empty `operations`; unknown repository -> 404; malformed `resource` -> 400.

### 4.2 Repositories - `/api/repositories`

| Method & path | Perm | Request | Success |
|---|---|---|---|
| `GET /` | - | - | 200 [RepositoryInfo]: owned repositories and those with a permission row |
| `POST /` | - | `{name, description? (<=500), privateRepo?=true, defaultBranch?="main", releaseEnabled?=false}` | 201 RepositoryCreated |
| `GET /{repoKey}/info` | read | - | 200 RepositoryInfo |
| `PUT /{repoKey}` | manage | `{name?, description?, defaultBranch?, privateRepo?}` | 200 RepositoryInfo; the key never changes |
| `DELETE /{repoKey}` | manage | - | 204; removes commits, blobs, branches, tags, PRs, releases, permissions |
| `GET /{repoKey}/settings` | manage | - | 200 Settings |
| `PUT /{repoKey}/settings` | manage | any of `releaseEnabled, taskRequired, autoIncrement, enforceSemanticVersioning` | 200 Settings. Changing `releaseEnabled` deletes the repository's releases and their assets: while releases exist it is 409 `releases_exist` unless the body also has `"deleteReleases": true`, and 409 `releases_published` while any is published (withdraw first) |
| `POST /{repoKey}/handshake` | any permission row | - | 200 Handshake |
| `GET /{repoKey}/permissions/effective` | any permission row | - | 200 EffectivePermission |
| `GET /{repoKey}/permissions` | manage | - | 200 [RepoPermission], owner first |
| `PUT /{repoKey}/permissions` | manage | `{userEmail? \| userUid?, 10 flags}` | 200 RepoPermission |
| `DELETE /{repoKey}/permissions?userEmail=&userUid=` | manage | - | 204, idempotent |

### 4.2.1 Protected paths

| Method & path | Perm | Request | Success |
|---|---|---|---|
| `GET /{repoKey}/path-rules` | manage | - | 200 `{"rules":[PathRule…]}`, ordered by id |
| `POST /{repoKey}/path-rules` | manage | `{path, access, userUid? \| email?, tokenId?}` | 201 PathRule |
| `DELETE /{repoKey}/path-rules/{id}` | manage | - | 204, idempotent and scoped to the repository |
| `GET /{repoKey}/path-rules/effective` | read | - | 200 EffectivePathAccess for the caller and their token |

Paths are case-sensitive. `/` matches every file, `dir/` matches descendants of that directory, and `file.ext`
matches one exact path. Apart from the root and the optional trailing slash, patterns use the repo-relative file
path rules and are limited to 1024 characters. A rule can apply to all members, a known user (`userUid` or a
verified `email`), or a token. If a user and token are supplied together, the token must belong to that user.
The longest applicable pattern wins within each layer. On the same pattern a user-specific rule takes precedence
over an all-member rule, then the newest rule wins within the same scope. The token layer is evaluated separately
and can only restrict the member layer. The effective result is flattened to the same longest-match format.
If the user or their token lacks `canPush`, the effective default is `read` and the rules list is empty. With `canPush` it defaults to
`write`. Owners and platform admins are subject to path rules. Read endpoints keep their existing permissions.

Writes compare paths including additions, modifications and deletions. A move checks both its old and new paths.
Sync pushes check each new commit against its first parent (or the empty tree for a root commit), and an existing
branch's head transition against its previous snapshot. Web commits and merges check the resulting target paths
using the caller's policy. A replaying rebase checks each newly produced commit. A denial returns
`403 path_forbidden` with sorted unique paths in the top-level `paths` array and the first paths in the message.
The branch heads and PR status stay unchanged on denial.

### 4.2.2 Task tokens

| Method & path | Perm | Request | Success |
|---|---|---|---|
| `POST /{repoKey}/task-tokens` | push | `{name, ttlMinutes?=120, writablePaths, canMerge?=false, kind?=ai, agent?, taskRef?, from?}` | 201 TaskTokenCreated |
| `GET /{repoKey}/task-tokens` | own or manage | - | 200 `{"tokens":[TaskTokenSummary…]}`, newest first |
| `DELETE /{repoKey}/task-tokens/{id}` | own or manage | - | 204, idempotent while the token is retained |
| `POST /{repoKey}/task-tokens/{id}/finish` | the token itself, its owner or manage | `{status: done\|failed\|cancelled, summary (markdown, 1-50000 chars)}` | 200 `{token: TaskTokenSummary, report: {pageId, version}}` |
| `GET /{repoKey}/tokens` | manage | - | 200 `{"tokens":[RepositoryToken…]}` for the Protected paths picker |

Task tokens can be issued using an SSO session, an SSO bearer token, or an existing token sent through Basic or Bearer auth.
Task tokens default to `kind: ai`. An AI parent can only issue AI task tokens (`kind: human` -> 400
`invalid_request` on `kind`). The child inherits the AI parent's agent when omitted.
The creation response is the only place the raw token is returned. Use `email` and `token` for Basic auth or `token` for Bearer auth.
Names must be nonblank and at most 255 characters. `ttlMinutes` is an integer from 1 through 10080.
`writablePaths` contains 1–50 Protected paths patterns (section 4.2.1). Each requested pattern must be writable
throughout the caller's effective path policy. For example, a protected file inside `src/` prevents delegating
all of `src/`. The token may read any path when it has repository read permission.

Task tokens inherit only the caller's read, pull, push, branch and tag permissions. Merge is granted only if
requested and allowed for the caller. Task tokens cannot manage the repository or bypass task policy.
A task token's original write scope is fixed. Protected paths rules can further restrict it, including via
rules on an ancestor token. When an existing token is used to issue a token, the new token records its parent
and expires no later than the parent. Revoking any token revokes its descendants, and an expired ancestor
makes descendants unusable. Expired and revoked task tokens remain visible in their summaries until
garbage collection purges them and their permissions and path rules, seven days after they became unusable.

The picker includes active PATs and active task tokens for this repository owned by its owner or its members.
An expired or revoked token returns `401 unauthorized`.

#### Task workspace

FullRepo has no task entity. A task lives in an external system; a task token only carries its plain-text reference.

* `taskRef` (`[A-Za-z0-9][A-Za-z0-9._-]{0,99}`, else 400 `invalid_request` on `taskRef`) binds the token to the branch
  `ai/<taskRef>`. A missing branch is created from `from` (branch, tag or commit; default: default-branch head) and needs
  the caller's `createBranch` permission (403 `forbidden`); it writes the usual `branch.create` audit event and fires
  `branch.created`. An existing branch is reused, so several tokens can work on one task. A token derived from a bound
  token inherits its `taskRef` and branch; asking for another `taskRef` is 403 `task_branch_only`. Without `taskRef`
  nothing is restricted.
* Branch lock: a bound token (and every token derived from it) may move only its branch head. Push, web commit and
  merges (branch or pull request) targeting another branch, branch create and delete, and tag create and delete return
  403 `task_branch_only` (the message names the allowed branch; the audit middleware records the block). Reading and
  opening pull requests are allowed. `writablePaths` and repository rules (4.13) still apply inside the branch.
* `TaskTokenCreated` and `TaskTokenSummary` add `taskRef|null`, `branch|null`, `finishedAt|null` and
  `finishStatus|null` (`done|failed|cancelled`).
* Finish: in one transaction the summary is saved in the Docs `reports` section as the page `Task <taskRef>` (slug
  `task-<taskref>`; if that page exists a new version is saved), `finishedAt`/`finishStatus` are set, the token and its
  descendants are revoked, the audit event `task.finish` `{tokenId, taskRef, status, reportPageId}` is written (never the
  summary) and the webhook `task.finished` is queued. A task token may only finish itself. Errors: 400 `invalid_request`
  (bad status or summary, token without `taskRef`), 403 (stranger), 404 `token_not_found`, 409 `task_already_finished`
  (already finished or revoked).

`GET /{repoKey}/tasks?before=&limit=` (read; `limit` 1..200, default 50) returns `{tasks:[{taskRef, branch, tokens,
activeTokens, lastActivityAt, finishStatus}], nextBefore|null}` for the task references of the retained task tokens, newest
activity first (`nextBefore` is an opaque cursor for `before`). `finishStatus` is the status of the latest finished token.
`GET /{repoKey}/tasks/{taskRef}` (read; 404 `task_not_found`) returns `{taskRef, branch, branchHead|null, defaultBranch,
tokens:[TaskTokenSummary], changes:{baseCommitId|null, headCommitId|null, files:[{path, change: ADDED|MODIFIED|DELETED}],
truncated}, blocked:[AuditEvent], findings:[Finding], pulls:[{id, title, status, targetBranch}], reports:[{pageId, title,
version, updatedAt}]}`. `changes` compares the merge base with the default branch to the task branch head (at most 1000
files). `blocked` lists up to 100 blocked audit events of the task's tokens, newest first. `tokens` follows the task token
list rule (own tokens, or all for a manager); other readers get `[]` and the rest of the view. Secrets never appear.

### 4.2.3 Repository audit

| Method & path | Perm | Query | Success |
|---|---|---|---|
| `GET /{repoKey}/audit` | manage | `actor?=ai\|human`, `outcome?=allowed\|blocked\|failed`, `action?`, `tokenId?`, `before?`, `limit?=50` (1..200) | 200 AuditPage |
| `GET /{repoKey}/audit/summary` | manage | `days?=7` (1..90) | 200 AuditSummary |

Both endpoints return 403 `permission_denied` for task tokens. Events sort by descending id. To continue,
pass `nextBefore` as `before`. A null cursor indicates the last page. The summary groups AI events by agent
(including a null group), sorts by event count descending and counts distinct token ids per group.

Successful push, commit creation, branch and tag creation/deletion, merges and token creation/revocation
are recorded after persistence. PAT mutations are account-level events. AI GET/HEAD requests on repository
routes record `repo.read` with the path suffix (without the query) and the matched route template.
Authenticated 403s on repository and PAT management routes record `blocked` with the API error code.
A `path_forbidden` event includes up to 20 denied paths in `details.paths`. Other AI 4xx/5xx on repository
routes record `failed`. Audit events store metadata only, including the prefix of the authenticated token.

| Action | Target | Details |
|---|---|---|
| `repo.read` | repository path suffix | `{route}` |
| `search` | `/search` | `{type,ref}` (query text is omitted) |
| `mcp.call` | tool name | `{tool,ref?,path?,id?}` |
| `push` | branch | `{branch, from, to, commits, paths}` (counts for commits and paths) |
| `commit.create` | branch | `{branch, commit, paths}` (path count) |
| `branch.create`, `branch.delete` | branch | `{}` |
| `tag.create`, `tag.delete` | tag | `{}` |
| `merge` | target branch | `{source, target, commit, pullId?}` |
| `token.create` | token name | `{tokenId, kind, agent, writablePaths?, canMerge?, expiresAt}` (up to 20 paths) |
| `token.revoke` | token name | `{tokenId}` |
| `finding.create`, `finding.confirm`, `finding.status` | file path | see 4.11 |

### 4.3 Browsing (perm `read`)

| Method & path | Success |
|---|---|
| `GET /{repoKey}/tree?ref=&path=` | 200 Tree (default: default branch, root). Unknown path -> empty `entries`; a file path -> that single entry |
| `GET /{repoKey}/commits?branch=&limit=100&fromCommit=` | 200 CommitHistory, newest first along `parent`; `fromCommit` inclusive; `branch` defaults to the repository's default branch |
| `GET /{repoKey}/commits/{ref}` | 200 CommitSnapshot (with `fileEntries`) |
| `GET /{repoKey}/blobs/{hash}` | 200 raw bytes, `application/octet-stream` |
| `GET /{repoKey}/content/{*path}?ref=&startLine=&endLine=&knownHash=` | 200 file bytes, headers `X-Fullrepo-Commit`, `X-Fullrepo-Blob` and `ETag: "<blob hash>"`; optional text line range. When `knownHash` (or `If-None-Match`) equals the blob hash: 304 without body, same headers |
| `GET /{repoKey}/search?q=` | 200 repository search (parameters and response below) |
| `GET /{repoKey}/outline?path=&ref=` | 200 file symbol outline (response below) |
| `GET /{repoKey}/graph/{status,map,file,symbol,impact}` | 200 repository map and code dependency graph (section "Repository map and dependency graph" below) |
| `GET /{repoKey}/history/{*path}?ref=&limit=100` | 200 FileHistory: commits along `parent` that changed the file |
| `GET /{repoKey}/blame/{*path}?ref=` | 200 Blame: every line attributed to the commit that last changed it |
| `GET /{repoKey}/compare?base=&head=&patch=false&ignoreWhitespace=false&paths=a,b` | 200 Diff; optional `paths` keeps changes at or under these files/folders (`stats` count only those) |
| `GET /{repoKey}/commits/{id}/diff?patch=&ignoreWhitespace=` | 200 Diff against `parent` (root commit: `baseCommitId:null`, every file ADDED) |

Diff: `changeType` is `ADDED | MODIFIED | DELETED`, files sorted by path. A file is `binary` when either side contains a
NUL byte in its first 8000 bytes; binary files have null line counts and patch. Text files always have
`linesAdded/linesDeleted/totalChanges`; `patch` (lines prefixed ` `, `+`, `-`) only with `patch=true`.
Line counts ignore a trailing newline. Unknown refs -> 404 `ref_not_found`; a branch without commits -> 409.

On `/content/{*path}`, `startLine` and `endLine` are inclusive, 1-based UTF-8 text line numbers.
Omit either bound to use the start or end of the file. An end beyond EOF is clamped. Invalid numbers,
an inverted range, a start beyond EOF, or a range on a binary file return 400 `invalid_request` with
`field`. A ranged response also sets `X-Fullrepo-Start-Line`, `X-Fullrepo-End-Line`,
and `X-Fullrepo-Total-Lines`. The raw `/blobs/{hash}` endpoint ignores line-range parameters.

#### Repository search

| Parameter | Meaning |
|---|---|
| `q` | Required. 1–200 characters after trimming. |
| `type` | `code`, `path`, `symbol`, `docs`, `commits`, `findings`, `pulls`, `tasks`, `releases`, or `all` (default). |
| `ref` | Branch, tag, or commit for code, path, and symbol search. Defaults to the repository's default branch. |
| `mode` | `text` (default, literal substring) or `regex` (only with `type=code`). |
| `case` | `true` for case-sensitive matching. Defaults to `false`. |
| `exact` | `true` for whole-word text matches or equality with a file basename or symbol name. Defaults to `false`. Regex mode uses the supplied expression. |
| `path` | Path prefix for code, path, symbol, and findings. |
| `ext` | Comma-separated extensions for code, path, and symbol, e.g. `rs,ts`. |
| `kind` | Symbol kind, one of `function`, `method`, `class`, `struct`, `interface`, `trait`, `enum`, `type`, `const`, `module`. |
| `section` | Restrict docs to `docs`, `context`, or `reports`. The default searches all three. |
| `branch` | Restrict commits and findings to the named branch, or pulls to that source or target branch. |
| `limit` | 1–100 per section. Defaults to 20 for a single type or 5 for `all`. |
| `offset` | Nonnegative, defaults to 0. Supply only with a single type. |
| `context` | 0–5 lines before and after a code match, default 2. |

The response includes `{query, type, ref, commit, index}` and the requested type sections.
`all` includes all nine sections. `commit` is the resolved snapshot commit ID, or null for an empty
repository. `index` has `{pending, skipped: {binary, tooLarge, error, generated}, skippedPaths, maxFileBytes}`.
`generated` counts paths that the commit's `.gitattributes` marks `linguist-generated`: they are left out of code
and symbol results (reason `generated` in `skippedPaths`); path search and reading still list them.
Counts are over distinct blobs in visible snapshot paths after `path` and `ext` filters for
`code`, `path`, `symbol`, and `all`. Other types report coverage for the whole default-branch
snapshot. `pending` counts blobs awaiting indexing. `skippedPaths` has up to 20 entries ordered
by path, each with `{path, reason}` and a reason of `binary`, `too_large`, or `error`. Several
paths can refer to the same blob. `maxFileBytes` is the configured indexing size limit in bytes.
Path search still lists skipped files. Code and symbol search omit them. Every section contains
`{total, offset, limit, hasMore, items}`. Code also includes `truncated`. When true, its total is a
lower bound and pages cover at most 1,000 matching files. Follow up an `all` request with a single type
to paginate that section.

| Section | Item fields |
|---|---|
| `code` | `path, commit, matchCount, matches: [{line, text, before, after}]`. Up to five matched lines per file. |
| `path` | `path, commit`. |
| `symbol` | `name, kind, path, line, commit`. |
| `docs` | `id, section, slug, title, snippet, outdated`. Matches non-archived pages by title or current content. |
| `commits` | `id, branch, message, createdAt`. Matches commit messages. |
| `findings` | `id, title, severity, status, path, lineStart, commitId`. Matches title, description, or path across statuses. |
| `pulls` | `id, title, status, sourceBranch, targetBranch, createdAt`. Matches title, description, or the numeric PR `id` as `N` or `#N`. |
| `tasks` | `taskRef, branch, tokens, finished, finishStatus, lastActivityAt`. Matches distinct task references. Search `docs` with `section=reports` for task reports. |
| `releases` | `version, versionType, message, commitId, createdAt`. Matches version or full message. Returns the first message line. |

Bad parameters return 400 `invalid_request` with `field`. Invalid patterns return 400 `invalid_regex`.
A database statement timeout returns 400 `search_timeout`. Search and outline require repository
read access. Task tokens are scoped to their own repository.

#### File outline

`path` is required and `ref` defaults to the repository's default branch. The response is
`{path, ref, commit, indexed, status, symbols: [{name, kind, line}]}` with symbols ordered by
1-based line. `indexed` has the same coverage shape as search's `index` for this one file.

#### Snapshot cache metrics

`GET /api/admin/search/snapshot-cache` returns 200 for authenticated system administrators
(`isAdmin`), 403 for other authenticated callers, and 401 for unauthenticated requests.

The JSON object contains counters `hits` (including requests that join an in-flight build),
`misses` (including requests with caching disabled), `evictions`, and `oversize_rejections`.
Gauges are `builds_waiting` (waiting for a build permit), `entries`, `cached_bytes`, and
`live_bytes` (all live snapshots in the process, including those held by active requests).

The response also includes `max_entries`, `max_bytes`, and `max_concurrent_builds`.
Configure them under `fullrepo.search.snapshot-cache` with kebab-case keys or use the
`FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_ENTRIES`, `FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_BYTES`,
and `FULLREPO_SEARCH_SNAPSHOT_CACHE_MAX_CONCURRENT_BUILDS` environment variables.
The defaults are 16 entries, 128 MiB, and 4 concurrent builds. Setting either cache size limit
to zero disables caching and shared builds. The byte budget covers estimated snapshot
memory. Active requests can temporarily exceed it, and the rest of the process, including
snapshot loading and parsing, uses additional memory.
`status` is `text`, `binary`, `too_large`, `error`, or `pending`. A missing file returns 404 `file_not_found`.

#### Repository map and dependency graph

Read access is required (task tokens only for their own repository). Every response carries `commit` and
`ref` (`ref` defaults to the default branch; a branch, tag or commit ID); an unknown ref returns 404
`commit_not_found`, an unknown path 404 `file_not_found`, bad parameters 400 `invalid_request` with `field`.
The graph of a default-branch tip is built in the background after the search indexer; for other refs it is
built on the first request. When a build does not finish within `fullrepo.graph.request-build-timeout-ms`
(default 3000) the response is 200 `{commit, ref, status:"building"}` without partial data and the build
continues; retry shortly. Every other response has `status` `ready` or `partial` and

```
coverage = {files, analyzed, pending, skipped, unsupported, generated, truncated, languages:[...], graph:"ready"|"partial"}
```

`pending` files (blob not indexed yet) make the graph `partial` and are completed by the background worker;
`skipped` files (binary, too large, unreadable) and `unsupported` files (languages without an analyzer) are never
analyzed. None of them is ever reported as "no dependencies". Lists accept `limit` (1-500, default 100) and,
when cut, `truncated` holds `{<list>: {total, shown}}`. Links have a `confidence`: `exact` (static import resolved
to a file), `resolved` (a name bound by an import to an existing definition) or `candidate` (the only definition
of that name, not bound by an import: a guess). Several definitions are `ambiguous` and produce no link; runtime
computed imports and calls are `dynamic` and produce no link. Candidates are returned only with
`include=candidates`. Symbols are `{path, name, kind, line, endLine, exported}`; methods are named `Class.method`.

| Endpoint | Response |
|---|---|
| `GET /{repoKey}/graph/status?ref=` | `{commit, ref, status: ready\|partial\|building\|pending_index, coverage, builtFrom, stats}`; `pending_index`: blobs are not indexed yet and no graph exists (nothing is built); `builtFrom` is the ancestor commit of an incremental build or null; `stats` is `{files, analyzed, pending, edges, bytes, millis, relinked}`. `coverage`, `builtFrom` and `stats` are null unless a graph exists. |
| `GET /{repoKey}/graph/map?ref=&path=&depth=` | `depth` 1-4 (default 2), `path` a directory. `{dirs:[{path, files, unanalyzed, languages:{lang:n}, symbols, exported:[<=10 names], entryPoints:[<=10 paths]}], dirDeps:[{from, to, edges}]}`. `dirs` has the scope directory itself and every directory below it up to `depth`, aggregated recursively. `entryPoints` are files that no other file depends on (exact or resolved) and that depend on something. `dirDeps` counts exact and resolved edges between directories at that depth only. |
| `GET /{repoKey}/graph/file?ref=&path=&include=` | `{path, lang, analyzed, factsTruncated, symbols, imports:[{spec, line, status: exact\|namespace\|external\|unresolved, paths?, namespace?}], uses:[{path, symbol?, fromSymbol?, line, kind, confidence}], usedBy:[{path, symbol?, toSymbol?, line, kind, confidence}], ambiguous:[{name, line, definitions}], dynamic:[{line, reason}]}`. `uses`/`usedBy` name the file on the other end in `path` and its symbol in `symbol`. A file without analysis has `analyzed:false`, `reason` (`pending`, `skipped`, `generated`, `unsupported`) and empty lists except `usedBy`. `generated`: the commit's `.gitattributes` marks the file `linguist-generated`. |
| `GET /{repoKey}/graph/symbol?ref=&path=&name=&include=` | `{definition, references:[{path, symbol?, line, kind, confidence}], ambiguous:{count}}`; `name` is a symbol name or `Class.method`; several matches in the file -> 400 `ambiguous_symbol` with `matches`; none -> 404 `symbol_not_found`. `ambiguous.count` is the number of references of that name that were not linked because several definitions exist. |
| `GET /{repoKey}/graph/impact?ref=&paths=a,b\|symbol=path#name\|base=&head=&depth=&include=` | Exactly one of `paths` (1-50 files), `symbol` or `base` with `head` (the graph is that of `head`). `depth` 1 to `fullrepo.graph.max-impact-depth` (5, default 2). `{changed:[{path, status, symbols, removedSymbols}], impacted:[{path, symbol?, distance, confidence, via:[path#symbol, ...]}], candidates:[...] (only with include), dynamic:[{path, line, reason}], notAnalyzed:[paths], depth}`. Reverse search over exact and resolved links; `confidence` is the weakest link on the shortest path; `via` is that chain without the hit (last 5 elements); `candidates` holds hits reachable only through candidate links. `dynamic` lists runtime-computed imports or calls in changed and impacted files, `notAnalyzed` changed files without analysis: neither means "no dependents". With `base`/`head`, `status` is `added`, `modified` or `deleted`; changed lines of modified files are matched to the innermost symbol of the new version (changes outside any symbol, or without indexed text, count for the whole file); symbols and files that exist only in `base` start from the files that used them there. |
| `GET /{repoKey}/context/files?ref=&paths=a,b\|taskRef=&budget=` | Server-computed facts for up to 50 files (or the files the task branch of `taskRef` changed since its merge base; `ref` then defaults to that branch), cut to `budget` characters (1000..200000, default 20000): `{ref, commit, budget, graph: ready\|building, missing:[paths], rules:[enabled kinds], projectContext:[{id, kind, title, outdated}], files:[{path, hash, lang, status, lines, symbols?:[{name, kind, line, endLine, hash}], symbolCount?, imports?:[paths], usedBy?:[paths]}], findings:[{id, branch, path, lineStart, lineEnd, severity, status, title}], docs:[{id, title, paths, outdated}], neighbors:[{path, hash, relation: imported\|user\|both}], truncated, omitted:{files?:[paths], findings?, docs?, neighbors?}}`. `imports`/`usedBy`/`neighbors` use exact and resolved graph links only. Over budget, a file first loses its symbol list (`symbolCount`), then is listed in `omitted.files`. Symbol `hash` = first 16 hex of SHA-256 over the symbol's lines with trailing spaces and blank lines dropped and their common leading indentation removed (moving or shifting the whole symbol keeps it; indentation changes inside it, e.g. a Python block, change it). Stateless: nothing about the caller is stored. |
| `GET /{repoKey}/context/changes?since=&ref=&paths=a,b&limit=` | Delta between `since` (commit ID or ref of this repository) and `ref`: `{ref, since, asOf, unchanged, files:[{path, status: added\|modified\|deleted\|renamed, hash, previousHash?, from?, linesAdded?, linesRemoved?, symbols?:{changed, added, removed}, outsideSymbols?:[{line, endLine}]}], impact:{status, impacted, dynamic, notAnalyzed, truncated}, findings, docs, rules:[{kind, enabled}], truncated:{files?:{total, shown}}}`. `paths` keeps files equal to or under the given paths; `limit` (1..500, default 100) bounds the file list; symbol deltas for up to 100 modified files. A deleted path whose blob was added elsewhere is `renamed`. `outsideSymbols`: changed lines of the new version (a deletion marks the line after it) that no symbol contains, merged into ranges. `impact` is `/graph/impact` with `base=since&head=asOf&depth=1`. Findings: on changed files, active or created/changed after `since` was pushed; rules: updated after that. `asOf` is the next `since`; the server keeps no cursor. |
| `POST /{repoKey}/context/freshness` | Body `{ref?, files?:[{path, hash}], symbols?:[{path, name, hash}]}` (1..500 items in total; perm `read`, audited as a read). `{ref, commit, fresh, stale, files:[{path, status: fresh\|changed\|deleted\|moved, hash?, sameContentAt?}], symbols:[{path, name, status: fresh\|changed\|missing\|deleted\|not_analyzed\|not_checked, line?, endLine?, hash?, matches?}]}`. `moved`: the path is gone but the same blob exists at `sameContentAt`. A symbol `name` is a plain name or `Class.method`; a fresh symbol returns its current lines. |
| `POST /{repoKey}/context/read` | Body `{ref?, files:[{path, startLine?, endLine?, symbol?, knownHash?}] (1..20), maxBytes? (1000..`fullrepo.mcp.max-response-bytes`, default 100000)}`; `symbol` excludes a line range. `{ref, commit, files:[{path, hash?, symbol?, startLine?, endLine?, totalLines?, content?, unchanged?, truncated?, error?, matches?}], truncated, omitted:[paths]}`. Content is cut at whole lines when `maxBytes` (total) runs out; later items are `omitted`. Per-item errors: `file_not_found`, `symbol_not_found`, `ambiguous_symbol` (with `matches`), `binary`, `too_large`, `not_analyzed`, `storage_error`. Perm `read`, audited as a read (`context.read`). |
| `GET /api/admin/graph/cache` | 200 for system administrators (403 otherwise): `{hits, misses, evictions, oversize_rejections, entries, cached_bytes, live_bytes, max_entries, max_bytes}` of the in-memory graph cache (weighted LRU keyed by repository and commit; graphs above `max_bytes` are not cached). |

For AI callers each request is audited as `graph.status|map|file|symbol|impact` (route only, no paths or content).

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
422 missing_objects -> 422 missing_parents -> 409 newHead unknown or not a descendant -> 403 path rules. No commits or refs are written on error.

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
| `POST /` | `{version?, versionType?: MAJOR\|MINOR\|PATCH, message?, jiraIssueKeys?:[…], channel?: stable\|beta, compatibility?: {minimumServer?, runnerProtocol?, minimumCli?}, sourceCommit?}` | 201 Release |
| `GET /latest?channel=stable\|beta` | - | 200 Release: newest by semantic version among the releases the channel receives (beta also receives stable) |
| `POST /{version}/publish` | - | 200 Release: offered at `/api/downloads` (manage; 409 `release_incomplete` without assets, 409 `release_ambiguous` with two builds for one component and platform). A published release is frozen |
| `DELETE /{version}/publish` | - | 200 Release: withdrawn from the downloads (manage) |
| `GET /{version}/assets` | - | 200 [Asset] |
| `PUT /{version}/assets/{name}?component=&os=&arch=[&target=][&agent=]` | raw bytes, header `X-Checksum-Sha256` | 201 Asset, 200 if the same content is there; 400 `checksum_required`/`checksum_mismatch`, 409 `asset_exists`, 409 `release_published`, 413 `asset_too_large` (push) |
| `GET /{version}/assets/{name}` | - | 200 bytes with `X-Checksum-Sha256`, `ETag`, `Content-Length` |
| `DELETE /{version}/assets/{name}` | - | 204 (manage; 409 `release_published`) |

Creating a release needs release mode and a commit on the default branch (else 400). The version is the given one or the
latest bumped by `versionType` (default `MINOR`, starting from `0.0.0`); `snapshotCommitId` = default-branch head. While
release mode is on, the default branch only changes through merges (direct pushes -> 403).

`channel` defaults to `beta` for a semantic pre-release (`1.2.0-beta.1`) and to `stable` otherwise; a pre-release on
`stable` is 400. Assets are immutable once uploaded and are stored by SHA-256 under `<blob path>/.releases/` (S3.2,
[docs/RELEASES.md](../docs/RELEASES.md)). Public, unauthenticated endpoints: `GET /api/version` always;
`GET /api/downloads`, `/api/downloads/manifest`, `/api/downloads/resolve`, `/api/downloads/homebrew/fullrepo.rb`,
`/api/downloads/{version}/{name}` and `/install.sh` only for the published releases of `releases.downloads-repository`
(else 404 `downloads_disabled`).

### 4.8 Task integrations - `/api/task-integrations`

`POST /`, `GET /`, `GET /{id}`, `PUT /{id}`, `DELETE /{id}`, `POST /{id}/fetch-tasks`: Jira/HTTP task-source configuration
used by releases (not repository-scoped). Integrations are server-wide and hold credentials: everything except `GET /`
needs a platform admin (else 403 `permission_denied`); for others `GET /` returns header names with empty values.
`fetch-tasks` follows the webhook outbound rule: no private, loopback or link-local targets unless
`fullrepo.webhooks.allow_private`.

### 4.9 Webhooks - `/api/repositories/{repoKey}/webhooks` (perm `manage`)

On a repository event the server POSTs JSON to every matching webhook. One delivery per webhook per triggering action; it
is queued in the same transaction as the action and sent by a background worker.

| Call | Body / query | Result |
| --- | --- | --- |
| `GET /` | | `{webhooks:[Webhook]}` |
| `POST /` | `{url, events:[…], secret?, pathFilter?, branchFilter?, enabled?=true}` | 201 Webhook |
| `GET /{id}` | | Webhook |
| `PUT /{id}` | any subset of the create body; empty `secret`/`pathFilter`/`branchFilter` clears it | Webhook |
| `DELETE /{id}` | | 204 |
| `POST /{id}/test` | | Delivery (a `ping` event sent at once, one attempt, no retries) |
| `GET /{id}/deliveries?limit=` | newest first, default 20, max 100 | `{deliveries:[Delivery]}` |
| `POST /{id}/deliveries/{deliveryId}/redeliver` | | Delivery (copy of the payload, new `deliveryId`, sent at once, normal retries) |

`Webhook` = `{id, url, events, pathFilter, branchFilter, enabled, hasSecret, createdAt, updatedAt, lastDelivery}`
(`lastDelivery` = `{id,status,responseCode,createdAt}` or null). The secret is write-only and never returned.
`Delivery` = `{id, deliveryId, event, status: pending|ok|failed, attempts, nextAttemptAt, responseCode, responseBody (first
2000 chars), createdAt, deliveredAt, payload}`.

Events: `push`, `branch.created`, `branch.deleted`, `tag.created`, `release.created`, `pull_request.opened`,
`pull_request.merged`, `pull_request.closed`, `file.added`, `file.modified`, `file.deleted`, `file.moved`, `task.finished`. Unknown event,
empty list, non-http(s) URL -> 400 `invalid_request`.
Automation events are `automation.run.pending` and `automation.run.finished`.

Filters: `branchFilter` is an exact branch name, or a prefix ending in `*` (`release/*`); it applies to push/file events,
branch events, release events (default branch) and pull-request events (target branch); not to tags. `pathFilter` is a
path prefix (`docs/`): the `files` array only lists matching files (a moved file matches on either path), and a webhook
with a path filter, or one subscribed only to `file.*` events, fires only if at least one file matches.

Request sent to the target: `POST` with `Content-Type: application/json` and headers `X-FullRepo-Event`,
`X-FullRepo-Delivery` (= payload `deliveryId`) and, when a secret is set, `X-FullRepo-Signature: sha256=<hex HMAC-SHA256
of the raw body with the secret>`. 10 s timeout, no redirects. Any 2xx is success; otherwise retries after 1m, 5m, 30m, 2h,
12h (6 attempts in all), then `failed`.

Push payload (`push`, also merges/PR merges and web commits, for the branch that moved):

```json
{"event":"push","deliveryId":"uuid","repository":{"key":"r","name":"R"},"branch":"main",
 "before":"<old head or null>","after":"<new head>","pusher":{"uid":"","email":"","name":""},
 "commits":[{"id":"","message":"","timestamp":"","authorUid":"","authorEmail":"","authorName":""}],
 "files":[{"change":"added|modified|deleted|moved","path":"","oldPath":"(moved)","blobHash":"(not for deleted)",
           "oldBlobHash":"(modified, deleted, moved)","size":123}]}
```

`files` compares the file maps of the old and new head; a blob hash removed at one path and added at another is `moved`.
For a new branch, `before` is null and the comparison base is the commit it forked from. `commits` lists the new commits
oldest first (at most the last 100). A webhook subscribed to `push` receives event `push` with all matching files; one
subscribed only to `file.*` events receives only the subscribed change types, and `event` is `file.<change>` of the first
change in the order moved, added, modified, deleted. Other events carry `repository`, `sender` (`{uid,email,name}`) and:
`branch.created|deleted` `{branch, head}`, `tag.created` `{tag, commitId, message}`, `release.created` `{release}`,
`pull_request.*` `{pullRequest}` (the pull-request JSON); `ping` carries `{hook}`. `task.finished` (the branch filter
applies to the task branch; the sender is whoever finished the task):

```json
{"event":"task.finished","deliveryId":"uuid","repository":{"key":"r","name":"R"},"taskRef":"MT-227","branch":"ai/MT-227",
 "status":"done|failed|cancelled","tokenId":42,"report":{"pageId":7,"version":1},
 "sender":{"uid":"","email":"","name":""},"finishedAt":"2026-12-03T10:00:00.000Z"}
```

SSRF: targets that are or resolve to loopback, private, link-local, CGNAT, multicast or unspecified addresses are refused
(create/update -> 400 `webhook_target_forbidden`; at delivery time the delivery fails) unless
`fullrepo.webhooks.allow-private` (env `FULLREPO_WEBHOOKS_ALLOW_PRIVATE`) is true. Other settings:
`fullrepo.webhooks.enabled` (worker on/off, default true), `poll-interval` (default `5s`). Errors: 404 `webhook_not_found`,
404 `delivery_not_found`.

### 4.10 MCP - `/mcp`

`POST /mcp` accepts one JSON-RPC 2.0 message and returns 200 with an `application/json` result or error.
Notifications return 202 with an empty body. The endpoint is stateless, with no session ID or SSE stream.
`GET` and `DELETE` return 405 `method_not_allowed`. A 401 includes a Bearer challenge with `resource_metadata` and adds `error="invalid_token"` for rejected credentials.
Disallowed browser origins return 403 `cors_rejected`.
The public RFC 9728 metadata is available at `/.well-known/oauth-protected-resource` and its `/mcp` variant.
JWTs on `/mcp` require the configured MCP audience and required scope (default `mcp:tools`).
REST keeps its API audience requirement. A valid MCP JWT missing the scope returns 403
`insufficient_scope` with a Bearer challenge containing `error="insufficient_scope"`,
`scope="mcp:tools"` (or the configured value), and `resource_metadata`.
An unsupported `MCP-Protocol-Version` returns 400, an `Accept` excluding JSON returns 406, and oversized
POSTs return 413. A call above the shared per-token or per-user quota returns 429 with JSON-RPC
`-32000` (`rate_limited`). Call timeouts return a tool error with code `timeout`.

| Method | Params | Result |
|---|---|---|
| `initialize` | `{protocolVersion}` | Supported versions are `2025-11-25`, `2025-06-18`, and `2025-03-26`. An unsupported or absent version falls back to `2025-06-18`. Returns tool capabilities, server info and instructions. |
| `ping` | - | `{}` |
| `tools/list` | - | `{tools:[...]}` with JSON Schemas and annotations for the tools below (read-only except the finding, docs and `finish_task` write tools) |
| `tools/call` | `{name,arguments?}` | Tool result with `content` and `isError`, plus `structuredContent` on success |

| Tool | Arguments |
|---|---|
| `list_repositories` | `{}` (a task token sees only its repository) |
| `get_task_scope` | `{}`; for a task token `{repo, taskRef, branch, writablePaths, canMerge, expiresAt}` (`taskRef` and `branch` are null for a token without task reference); any other caller gets `isError:true` `not_task_token` |
| `finish_task` | `{status: done\|failed\|cancelled, summary}` (write); finishes the calling task token (POST `/task-tokens/{id}/finish`); returns the finish response; not a task token -> `isError:true` `not_task_token` |
| `get_task` | `{repo, taskRef}`; the REST task view |
| `get_tree` | `{repo, ref?, path?, offset? (default 0)}`; at most 1000 entries from `offset`, `nextOffset` (null at the end); entries without `url`, directories without `blobHash`, no `repoKey` |
| `read_file` | `{repo, path, ref?, startLine?, endLine?, knownHash?}`; the result has `hash` (blob); with a current `knownHash` it is `{path, ref, commit, hash, unchanged: true}` without content |
| `get_repo_map` | `{repo, ref?, path?, depth? (1..4)}`; REST `/graph/map` |
| `get_dependencies` | `{repo, path, ref?, direction? (imports\|dependents\|both, default both), includeCandidates?}`; REST `/graph/file` without the unused half |
| `find_references` | `{repo, path, symbol, ref?, includeCandidates?}`; REST `/graph/symbol` |
| `get_impact` | `{repo, ref?, paths? (array), symbol? (path#name), base?, head?, depth? (1..5), includeCandidates?}`, exactly one of `paths`, `symbol`, `base`+`head`; REST `/graph/impact`. While the graph is being built the result has `status:"building"` and its text says so. |
| `read_files` | `{repo, ref?, files: [{path, startLine?, endLine?, symbol?, knownHash?}] (1..20), maxBytes? (1000..max response, default 100000)}`; REST `POST /context/read`. Text content: a header line per item then its raw content; `structuredContent` is the REST JSON |
| `get_code_context` | `{repo, ref?, paths? (array, 1..50), taskRef?, budget? (1000..200000)}`; REST `/context/files` |
| `get_changes_since` | `{repo, since, ref?, paths? (array), limit? (1..500)}`; REST `/context/changes` |
| `check_freshness` | `{repo, ref?, files? ([{path, hash}]), symbols? ([{path, name, hash}])}`, read-only; REST `POST /context/freshness` |
| `list_commits` | `{repo, branch?, limit? (1..100, default 30), fromCommit?, includeFiles? (default false)}`; commits without `files` unless `includeFiles`, null fields dropped |
| `get_commit` | `{repo, ref, patch? (default false), includeFiles? (default true)}`; `ref` is a branch, tag or commit ID (`id` is a legacy alias). Omits `fileEntries` and uses the resolved commit ID for `diff` when `patch` is true. |
| `compare` | `{repo, base, head, patch? (default true), paths? (array)}` |
| `list_branches` | `{repo}` |
| `list_pulls` | `{repo, status? (open, closed, merged), limit? (1..100, default 30), offset? (default 0)}` |
| `get_pull` | `{repo, id (integer)}` |
| `get_pull_checks` | `{repo, id (integer)}`; the REST checks document (section 4.13) |
| `get_rules` | `{repo}`; `{rules:[...]}` with only the enabled rules, each with `description` (section 4.13) |
| `report_finding` | `{repo, ref, path, lineStart?, lineEnd?, category, severity, rule?, title, description?, pullId?}` (write, `read`) |
| `list_findings` | `{repo, status?, severity?, category?, path?, branch?, pullId?, blocking?, before?, limit? (1..200)}` |
| `get_finding` | `{repo, id (integer)}` |
| `confirm_finding` | `{repo, id (integer)}` (write, `read`) |
| `update_finding_status` | `{repo, id (integer), status, reason}` (write, `push`) |
| `get_project_context` | `{repo}` |
| `list_docs` | `{repo, section?}` |
| `read_doc` | `{repo, id (integer), version?}` |
| `write_doc` | `{repo, id?, section?, contextKind?, parentId?, title, content, baseVersion?, message?}` (write, `push`; updates require `baseVersion`) |
| `mark_doc_outdated` | `{repo, id (integer), reason}` (write, `push`) |
| `list_automation_runs` | `{repo?, status? (default pending), limit?}` |
| `claim_automation_run` | `{repo, runId}` (write, `read`) |
| `complete_automation_run` | `{repo, runId, status, summary, outputs?, error?, retry?}` (write, `read`) |

`repo` is the repository key. Tools use the same permissions and task-token scope as the REST endpoints.
The finding, docs and `finish_task` write tools have `readOnlyHint:false` and `destructiveHint:false`.
An AI closing a blocking finding receives `isError:true` and `human_approval_required`.
The `initialize` instructions map every tool to its purpose (overview, find, read code, relations, history, changes since
a known commit, rules and reviews, findings, docs and reports, task tokens, automations); they are options, not a required
order. Under a task token `get_task_scope` shows the branch and writable paths and `finish_task` ends the task.
`get_project_context` is a good start on an unfamiliar repository and `get_rules` before changing code, so commits are not
rejected by repository rules. AI actors cannot approve pull requests. For `write_doc` updates, obtain the
`baseVersion` from `read_doc`. A conflicting edit returns `doc_version_conflict` and `currentVersion`
in `structuredContent`. Re-read the document and merge your changes before retrying.
Results include one `{type:"text",text}` item. Successful JSON results provide compact JSON text and the
corresponding structured value. Above 256 KiB, the text ends with a truncation line within that limit and
the structured value contains `{truncated:true,message,partial}`, with the same capped text in `partial`.
`read_file` returns UTF-8 text or a prefix up to 256 KiB in both views. The structured fields are
`{path,ref,commit,size,truncated,binary,content}`. Files containing NUL or invalid UTF-8 return
`Binary file, N bytes` as text plus `binary:true` and `content:null` in the structured result.

API errors return `isError:true` and text `<error code>: <message>`. JSON-RPC errors are `-32700` for
invalid JSON, `-32600` for an invalid request (including batches), `-32601` for an unknown method, and
`-32602` for an unknown tool or invalid arguments.

`list_commits` returns `nextCursor` for use as `fromCommit`. `list_pulls` returns `nextOffset` for
use as `offset`. `get_tree` caps entries at 1,000 and reports `truncated`. The modern protocol
versions return `{repositories:[...]}` for `list_repositories`, while the 2025-03-26 and headerless
responses keep the array. See [contract B5](../docs/AI-NATIVE-B-CONTRACT.md#b5-hardening-owner-requirements-2026-12-02)
for configuration and output schemas.

Each `tools/call` records one `mcp.call` audit event for any actor. The target is the tool name and
details contain only `tool` and any applicable `ref`, `path`, or `id`. Internal reads do not add
`repo.read` events.
OAuth JWT calls to `/mcp` record `actorKind: ai` and `agent` from `azp` (trimmed to 100 characters, `oauth` if absent or unusable). REST JWT actions retain `actorKind: human` and `agent: null`.

#### MCP compact answers (O, 2026-12-03)

MCP answers drop repeated or derivable fields by default; the REST endpoints keep their shapes. No legacy mode: no client in
this repository reads the dropped fields (web only builds connection config, VS Code and CLI use REST, benchmark scripts pass the
text to the model).

| Tool | Dropped | Source |
|---|---|---|
| `list_commits` | per commit `files` and null fields | `includeFiles: true`, `get_commit`, `get_tree` |
| `get_tree` | `repoKey`, entry `url`, directory `blobHash: null` | `repo`; `/api/repositories/{repo}/blobs/{blobHash}` |
| `search` | item `commit` | top-level `commit` |
| graph and context tools | `path` inside symbol objects equal to the enclosing object's `path` | enclosing `path` |

`read_files`: content is cut at whole lines when `maxBytes` (at most `max-response-bytes - 4096`) runs out; the cut item
keeps `truncated` and its `endLine`, every later item is in `omitted` (request order); an item whose first line does not fit
is omitted, not returned empty. Errors and `unchanged` items cost no content. `symbol` matches a plain name or `Class.method`
(Rust methods also `Type.method`); several definitions -> `ambiguous_symbol` with `matches:[{name, line, endLine}]`.

### 4.11 Findings - `/api/repositories/{repoKey}/findings`

Concrete issues reported by humans and AI agents. Findings are never deleted (`DELETE` on any findings path
is 405 `method_not_allowed`). The reporter identity always comes from the authenticated user.

| Method & path | Perm | Success |
|---|---|---|
| `POST /findings` | read | 201 `{finding, created:true}`; 200 `{finding, created:false}` when the fingerprint already exists (the caller is added as reporter) |
| `GET /findings` | read | 200 `{findings:[Finding], nextBefore}` |
| `GET /findings/{id}` | read | 200 Finding plus `reporters` and `history` |
| `POST /findings/{id}/confirm` | read | 200 `{finding, created:false}`; adds the caller as reporter, no status change |
| `POST /findings/{id}/status` | push | 200 `{finding}` |
| `GET /findings/stats?days=90` (1..365) | read | 200 `{agents:[{agent, actorKind, reported, confirmed, falsePositive, dismissed, fixed, open, precision}]}` |

Create body `{ref, path, lineStart?, lineEnd?, category, severity, rule?, title, description?, pullId?}`.
`category` is `security|bug|performance|quality|documentation|other`, `severity` is
`info|low|medium|high|critical`. `ref` is a branch, tag or commit ID; the finding is tracked on that branch,
otherwise on the default branch. `path` must be a file at that commit and the lines (1-based, inclusive;
`lineEnd` defaults to `lineStart`; both omitted = whole file) must lie inside it. `title` 1..200, `rule`
at most 128, `description` at most 10000 characters. `pullId` must belong to the repository. Invalid input is
400 `invalid_request` with the field name in the message (an unknown `ref` is also 400).

`fingerprint` is computed by the server: sha256 of `path`, `category`, `rule` (or the lowercased trimmed title)
and a hash of the reported lines at `ref` (lines trimmed, blank lines dropped), so moved code keeps its
fingerprint. A closed finding (`dismissed`, `false_positive`, `fixed`) stays closed when re-reported. A reporter
counts once per `(actorKind, agent, user)`.

Status body `{status, reason}` (`open|confirmed|dismissed|false_positive|fixed|needs_recheck`, reason 1..2000
characters, status must differ from the current one). Closing a blocking finding (`severity` high/critical and
status `open`, `confirmed` or `needs_recheck`; reported as `blocking`) as an AI actor is 403
`human_approval_required`; a human actor (JWT or human PAT) may. Every change appends to the history; the creating
report writes the first entry (`null` -> `open`, reason `reported`). History and reporters are oldest first.

Finding: `{id, branch, commitId, pullId, path, lineStart, lineEnd, category, severity, rule, title, description,
fingerprint, status, statusReason, statusChangedAt, blocking, createdAt, createdBy:{email, actorKind, agent,
tokenName}, reporterCount}`. `history[]` entries: `{fromStatus, toStatus, reason, actor:{email, actorKind, agent},
createdAt}` (all actor fields null for system changes); `reporters[]`: `{email, actorKind, agent, commitId,
createdAt}`.

List query: `status`, `severity` (comma lists), `category`, `path` (exact, or a prefix ending in `/`), `branch`,
`pullId`, `agent`, `blocking` (`true|false`), `before` (id cursor), `limit` (1..200, default 50). Newest first;
pass `nextBefore` as `before`. Stats group findings created in the window by the creator's `(actorKind, agent)`
(`agent` null for humans); `open` counts `open` and `needs_recheck`; `precision = (confirmed+fixed) /
(confirmed+fixed+falsePositive)` or null.

Re-check: after a branch head update (push, `POST /commits`, branch merge, pull request merge), every `open` or
`confirmed` finding on that branch whose file was deleted, or changed on the reported lines (whole-file findings:
any change of the file; the old tip to new tip line diff is compared), becomes `needs_recheck` with a system
history entry (null actor) and reason `code changed in <first 8 characters of the new commit>`. This runs after
the update commits and never fails it.

Audit actions: `finding.create` (target path, `{findingId, severity, category, created}`), `finding.confirm`
(`{findingId}`) and `finding.status` (`{findingId, from, to}`). Descriptions are never audited.

### 4.12 Native Docs and Project Context - `/api/repositories/{repoKey}`

| Method and path | Permission | Request and response |
|---|---|---|
| `GET /docs?section=&includeArchived=false` | read | 200 `{pages:[PageSummary]}` ordered by section, parent, position, and title |
| `POST /docs` | push | `{section?,contextKind?,parentId?,title,slug?,content,message?,position?}` → 201 Page. Context pages may omit `title`. |
| `GET /docs/{id}?version=` | read | 200 Page. With `version`, returns that revision's title, content, version and author with the page's current metadata and paths. |
| `GET /docs/{id}/versions` | read | 200 `{versions:[{version,title,message,author,createdAt}]}` newest first |
| `PUT /docs/{id}` | push | `{title?,content,baseVersion,message?,parentId?,position?}` → 200 Page. Pass `parentId:null` to move a page to the root. |
| `PUT /docs/{id}/paths` | push | `{paths:[...]}` replaces the page's bindings → 200 Page |
| `POST /docs/{id}/outdated` | push | `{outdated,reason}` sets or clears the flag → 200 Page |
| `POST /docs/{id}/archive` | push | `{reason}` archives the page → 200 Page |
| `GET /docs/{id}/events` | read | 200 `{events:[{id,kind,reason,actor,createdAt}]}` oldest first |
| `GET /context` | read | 200 `{sections:[{kind,title,pageId,content,version,outdated,updatedAt}]}` |
| `DELETE` on a Docs or Context endpoint | — | 405 `method_not_allowed` |

Page fields are `{id,section,contextKind,parentId,slug,title,position,version,content,outdated,
outdatedReason,outdatedAt,archived,paths,createdAt,updatedAt,updatedBy}`. PageSummary omits `content`
and `paths`. Actor objects contain `{email,actorKind,agent}`, with null fields for system events.
Versions are 1-based. A stale save returns 409 with `{error:"doc_version_conflict",message,currentVersion}`.
Archiving hides a page from the default list and Project Context. Its page and history remain readable.

Sections are `docs` (the default), `context`, and `reports`. Only docs pages can have a parent,
which must be an active docs page in the same repository. Cycles return 400. Sibling slugs must
be unique (409 `doc_slug_conflict`), contain 1–100 lowercase ASCII letters, digits or hyphens,
and default to a slug generated from the title. Titles are limited to 200 characters, content to
200,000 and version messages to 500. Invalid input returns 400 `invalid_request` and identifies
the field in the message.

Project Context always returns `overview`, `architecture`, `business_rules`, `coding_standards`,
`access_rules` and `known_issues`, in that order. A missing page has null `pageId`, `content`,
`version`, and `updatedAt`, and `outdated:false`. Context pages require `contextKind`, default
their title to the kind in words, and allow one active page per kind (409 `context_exists`).

Each page can bind up to 50 repository paths using path-rule syntax. A trailing slash denotes a
folder prefix and other patterns match files exactly. A default-branch head update makes matching
active pages outdated and appends a system event. Marking a page outdated or current takes a reason
of 1–2,000 characters. Saving a version clears the flag and records a `current` event. Audit records
`doc.create`, `doc.update`, `doc.paths`, `doc.outdated` and `doc.archive` without Markdown or version messages.

### 4.13 Repository rules - `/api/repositories/{repoKey}`

Repository-wide guard rails for humans and AI alike (there is no bypass). Every rule is **off by default**, so repositories
that never enable one behave exactly as before. They sit next to the per-user/per-token protected paths (4.2.1).

| Method & path | Perm | Success |
|---|---|---|
| `GET /rules` | read | 200 `{rules:[Rule]}`: every kind in the order below, defaults for unset ones |
| `PUT /rules/{kind}` | manage | 200 Rule. Body `{enabled?, config?}`, at least one; an omitted part keeps the stored value (defaults for a new rule). Unknown `kind` 404 `rule_not_found`; invalid config 400 `invalid_request` naming the field (`config.patterns`, `config.approvals`, ...). Audited as `rule.update` (target kind, details `{kind, enabled, config}`) |
| `GET /pull-requests/{id}/checks` | read | 200 `{mergeable, checks:[{rule, passed, message, details}], approvals:{required, valid, approvers:[{email, commitId, current}]}}` |
| `POST /pull-requests/{id}/approval` | push | 200 the checks document after approving the current source head. Author: 403 `self_approval`; AI actor: 403 `human_approval_required`; pull request not `OPEN`: 400 `invalid_request`. Approving again refreshes the approval to the current head. Audited as `pull.approve` |
| `DELETE /pull-requests/{id}/approval` | push | 204; withdraws the caller's approval |

Rule: `{kind, enabled, config, description, updatedAt, updatedBy}` (`updatedAt`/`updatedBy` null while never changed;
`updatedBy` is the e-mail). `config` is always the full normalized object (missing fields are filled with the defaults
below; unknown fields are rejected). Path patterns are globs on repository paths: `*` any characters except `/`, `**`
any number of path segments (also none), `?` one character; a pattern without `/` matches the file name at any depth
(`.env*` matches `a/b/.env.local`); a trailing `/` matches everything below that directory. At most 50 patterns, each 1..512
characters, no leading `/`, no empty segments, at most four `**` segments. Branch lists hold at most 50 exact names.

| `kind` | `config` (defaults) | Effect |
|---|---|---|
| `blocked_paths` | `{patterns: [".env", ".env.*", "**/*.pem", "**/id_rsa"]}` | Any change (add, modify, delete) to a matching path is rejected on push, web commit, branch merge and PR merge (merges: the paths the merge changes on the target) |
| `protected_paths` | `{patterns: ["**/migrations/**"], branches: ["main"]}` | Push, web commit and branch merge to a listed branch that touch a matching path are rejected; a PR merge into it needs at least one valid human approval |
| `branch_review` | `{branches: ["main"], approvals: 1}` (`approvals` 1..5) | Push, web commit and branch merge into a listed branch are rejected; a PR merge needs `approvals` valid approvals |
| `secret_scan` | `{extraPatterns: []}` (regexes, at most 20, each 1..512 characters) | On push and web commit the added lines of changed text files (valid UTF-8, at most 1 MiB; a line that already existed in the old file is not new) are scanned; any hit rejects. Built-in: AWS access key ids, `-----BEGIN ... PRIVATE KEY-----`, FullRepo tokens `fr_...`, GitHub `gh[pousr]_...`, Slack `xox[baprs]-...`, and `(password\|secret\|api[_-]?key\|token)\s*[:=]\s*['"][^'"]{8,}['"]`. The violation names `path:line` and **never the matched text** |
| `commit_task_reference` | `{pattern: "[A-Z][A-Z0-9]+-[0-9]+", branches: []}` (empty = all branches) | Every new commit message on push and web commit to a listed branch must match the regex (`commits` lists the offenders) |
| `ai_changes_human_approval` | `{}` | (a) An AI actor cannot push, web-commit or branch-merge directly into the default branch. (b) A PR whose source branch received a push or web commit from an AI actor (audit actions `push`/`commit.create`, outcome allowed, target = branch) needs one valid human approval to merge |
| `findings_block_merge` | `{severities: ["high","critical"]}` (any of `info|low|medium|high|critical`, at least one) | Branch merge and PR merge are rejected while findings of those severities with status `open`, `confirmed` or `needs_recheck` exist whose `branch` is the source branch or whose `pullId` is the PR |

**Evaluation.** One evaluator serves `POST /sync/push`, `POST /commits`, `POST /branches/merge` and
`POST /pull-requests/{id}/merge`; it runs inside the request's transaction before the branch head moves and reports
**all** failing rules. Failure is 403 `rule_violation`:
`{error, message, violations:[{rule, message, paths?, commits?, findings?}]}` (`message` is the first violation's
message plus the count of the others). Violations come in a fixed evaluation order (blocked paths, protected paths, branch review, AI rule, findings), with `secret_scan` and
`commit_task_reference` last. Merges are checked after the merge result is computed (nothing is stored when a rule
fails); a merge conflict is reported before rules, and `Already up-to-date` merges are not checked. A PR `dryRun` merge
returns the same 403. The audit middleware records the block as `outcome: blocked`, `reason: rule_violation` with
`details: {rules: [kinds]}`; matched text and descriptions are never audited.

**Approvals.** One per user per pull request. An approval is *valid* when it was given by a human actor with push
permission who is not the PR author, on the **current** head of the source branch; a new push to the source branch (or
revoking push access) makes older approvals not count (they stay listed with `current:false`). `approvals.required` is
the highest number any enabled rule needs for this PR (0 when none), `valid` the number of valid approvals.

**Checks.** `checks` holds one entry per enabled rule that applies to a PR merge (`blocked_paths`, `protected_paths`,
`branch_review`, `ai_changes_human_approval`, `findings_block_merge`), each with `passed`, a `message` (`Passed` when it
passed) and `details` (`paths`, `findings` of the failure, else `{}`). `mergeable` is true when the PR is `OPEN` and
every check passed; it does not predict merge conflicts. Path-based checks use the paths the source branch changed since
the merge base.

## 5. Response shapes

```
Self                {userId, userUid, email, displayName|null, isAdmin, tokenId|null, authMethod: bearer|session|pat, actorKind: human|ai, agent|null}
AuthConfig          {issuer, audience, cliClientId, scopes, authorizationEndpoint, tokenEndpoint, deviceAuthorizationEndpoint, loginUrl, logoutUrl}
AccessReport        {user_id, roles:[str], operations:[str], sources:[{permission, source, role_id|null, grant_id|null, resource_role|null, via|null}], resource|null, version}
TokenResponse       {id, tokenName, rawToken, tokenPrefix, expiresAt|null, createdAt, lastUsedAt|null, revoked, kind: human|ai, agent|null}
TokenSummary        {id, tokenName, tokenPrefix, expiresAt|null, createdAt, lastUsedAt|null, revoked, kind: human|ai, agent|null}
TokenPermission     {repoKey, <10 flags>}
TaskTokenCreated    {id, name, token, email, expiresAt, repoKey, writablePaths:[str], canMerge, kind: human|ai, agent|null}
TaskTokenSummary    {id, name, ownerEmail, prefix, writablePaths:[str], canMerge, createdAt, expiresAt, lastUsedAt|null, revoked, parentTokenId|null, kind: human|ai, agent|null}
RepositoryToken     {id, name, ownerEmail, prefix, expiresAt|null, revoked}
AuditPage           {events:[AuditEvent], nextBefore|null}
AuditEvent          {id, occurredAt, actorKind: human|ai, agent|null, userEmail|null, tokenId|null, tokenName|null, tokenPrefix|null, action, target|null, outcome: allowed|blocked|failed, reason|null, details}
AuditSummary        {since, total, ai, blocked, agents:[{agent|null, tokens, events, blocked, lastSeenAt}]}
Permissions         {<10 flags>}
RepoPermission      {repoKey, userUid, userEmail, owner, <10 flags>}
EffectivePermission {source: OWNER|USER_REPO|TOKEN_OVERRIDE, tokenId|null, permissions:Permissions}
PathRule            {id, path, access: read|write, userUid|null, userEmail|null, tokenId|null, tokenName|null, createdAt}
EffectivePathAccess {default: read|write, rules:[{path, access: read|write}]}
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
Release             {id, version, versionType|null, message|null, snapshotCommitId, createdBy|null, createdAt, channel, compatibility|null, sourceCommit|null, publishedAt|null, tasks:[{jiraIssueKey, jiraIssueType, versionType}], assets:[Asset]}
Asset               {name, component, os, arch, target|null, agent|null, size, sha256, contentType, createdAt}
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
`GET /auth/login` and `/auth/callback` 30/min (configurable, `FULLREPO_RATE_LIMITS_LOGIN`).
Exhausted -> 429 `rate_limit_exceeded`. Sync uploads: at most 8 concurrent per user across repositories; the next one
gets 429 `too_many_concurrent_uploads`.

### 6.3 CORS

Allowed origins from `fullrepo.cors.allowed-origins` (default `http://localhost:3000,http://localhost:8080`), methods
`GET,POST,PUT,DELETE,PATCH,OPTIONS`, any headers, credentials allowed, max-age 3600, exposed headers
`Authorization, Content-Type, X-Total-Count`. Other origins -> 403 `cors_rejected`.

### 6.4 Concurrency

Writes lock the repository row, then the branch row, so pushes to one repository are serialised; of two pushes with the
same expected head exactly one succeeds. Path rule changes take the same repository lock as content writes.
Blob uploads are content-addressed and idempotent.

## 7. Running the tests

```
contract-tests/run.sh                         # start cli/target/release/fullrepo-server, run, stop
SERVER_URL=http://127.0.0.1:9000 contract-tests/run.sh   # use a running server (nothing started or reset)
contract-tests/run.sh -- --test-threads=4 sync_          # extra args go to `cargo test --no-fail-fast`
```

Environment: `FULLREPO_BASE_URL` (set by `run.sh`), `FULLREPO_BLOB_DIR` (optional). Tests: `tests/common/mod.rs`
(client, factories, pack and commit builders, `assert_shape`), `auth.rs`, `repos.rs`, `browse.rs`, `sync.rs`,
`branches.rs`, `authoring.rs`, `pulls.rs`, `releases.rs`, `diff_history.rs`, `security.rs`, `regressions.rs`, `task_tokens.rs`.
Every test creates its own user and repository, so tests run in parallel against one database.

`run.sh` starts the server with `FULLREPO_DATABASE_URL=postgres://fullrepo_user@localhost:55432/fullrepo_contract`,
`FULLREPO_PORT=<free port>` and `FULLREPO_BLOB_PATH=<temp dir>`. PostgreSQL is the Docker container `fullrepo-test-pg`
(started if absent); only the `public` schema of `fullrepo_contract` is ever dropped.

## Automations and run queue

Repository routes below are relative to `/api/repositories/{key}`. Reads and agent actions
require repository read permission. Definition writes, manual runs, and cancellation require
repository management permission and a human actor. Definitions and runs expose UTC timestamps.

| Method and path | Request and response |
|---|---|
| `GET /automations` | Returns `{"automations":[...]}`. |
| `GET /automations/templates` | Returns `{"templates":[...]}` with default trigger types, schedules, events and instructions. |
| `POST /automations` | Select a `kind` and optionally override template defaults with `name`, `triggerType`, `schedule`, `timezone`, `events`, `branchFilter`, `pathFilter`, `instructions`, and `enabled`. Returns the definition (201). |
| `GET /automations/{id}` | Returns the definition, including `nextRunAt`, `lastRunAt` and `skippedRuns`. |
| `PATCH /automations/{id}` | Update mutable fields. Use null to clear a filter. Returns the updated definition. |
| `POST /automations/{id}/run` | Enqueue a manual run (201). Returns 409 `run_already_claimed` if an agent is already running this automation. |
| `GET /automation-runs` | Optional `status`, `automationId`, `limit` (1–100, default 50) and `offset` (default 0). Returns `{"runs":[...]}`. |
| `GET /automation-runs/{id}` | Returns the run. |
| `POST /automation-runs/{id}/cancel` | Cancels a pending or running run. |
| `POST /automation-runs/{id}/claim` | Atomically claims a pending run. Returns the run with `instructions` and `leaseExpiresAt`, or 409 `run_not_pending`. |
| `POST /automation-runs/{id}/heartbeat` | Extends the claiming actor's active lease. |
| `POST /automation-runs/{id}/complete` | Pass `status` (`completed` or `failed`), `summary`, and optional `outputs` (`findings`, `docs`, `reports` ID arrays), `error` and `retry`. Output IDs must be from this repository and written by the claiming token after claim. Invalid IDs return 400 with `invalidOutputs` by field. |

`GET /api/automation-runs?status=pending` lists pending runs from repositories the caller can
read, oldest first. Each run carries the repository key in `context.repository`. Heartbeat
and complete return 403 for a different token and 409 for an expired lease or a run that has
already left `running`.

Each repository may have up to 20 definitions. Invalid fields return 400 with `field`.
Scheduled definitions use five-field cron and an IANA timezone (default UTC). The minimum
interval is 15 minutes. Event definitions subscribe to `pull.opened`, `pull.updated`,
or `push`. Set `enabled=false` to disable automatic triggers.

Webhook subscribers receive `automation.run.pending` when a run enters the queue, including
on retry, and `automation.run.finished` when it reaches a terminal status. Payloads carry
`runId`, `automationId`, `name`, `kind`, the repository, trigger, status, attempts, and context.
Pending deliveries include at most 2,000 characters of instructions and a `truncated` flag.

Scheduler settings under `fullrepo.automations` are `enabled` (true), `tick-seconds` (30),
`lease-minutes` (30), `max-attempts` (3), and `queue-ttl-hours` (24). Failed attempts requeue
while attempts remain unless the claimer passes `retry:false`. An exhausted lease fails with
`timeout` and a stale queue entry fails with `no_agent`.
