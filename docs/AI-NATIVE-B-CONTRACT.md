# Phase B contract — MCP skeleton (read-only)

Shared contract for B1–B4 of `docs/AI-NATIVE-PLAN.md`. Decision (2026-12-02): MCP lives **inside
the server as the `/mcp` endpoint**, not as a separate binary.

## B1. Endpoint and transport

- MCP **Streamable HTTP** transport, stateless: `POST /mcp` takes one JSON-RPC 2.0 message and
  answers with `Content-Type: application/json` (no SSE stream, no `Mcp-Session-Id`).
  - Request (has `id`) → 200 with the JSON-RPC response.
  - Notification (no `id`, e.g. `notifications/initialized`) → 202, empty body.
  - JSON array (batch) or invalid JSON-RPC → 200 with error `-32600`; parse error → `-32700`.
  - `GET /mcp` and `DELETE /mcp` → 405 (`method_not_allowed`).
- Methods: `initialize`, `ping`, `tools/list`, `tools/call`. Anything else → `-32601`.
- `initialize`: supported protocol versions `2025-11-25`, `2025-06-18`, `2025-03-26`. Echo the
  client's `protocolVersion` if supported, otherwise answer with `2025-06-18`.
  `capabilities: {"tools": {"listChanged": false}}`, `serverInfo: {"name": "fullrepo", "version": <crate version>}`,
  `instructions`: one short paragraph saying the tools are read-only and scoped to the caller's access.
- Auth: `/mcp` is behind the normal authentication middleware. Accepted credentials:
  - `Authorization: Bearer fr_…` — **new**: a PAT or task token without an identifier
    (look it up by prefix, verify the hash, same expiry/revocation/lineage checks as Basic).
  - existing Basic `email:fr_…` and SSO JWT Bearer.
  - A missing or invalid credential on `/mcp` → 401 with `WWW-Authenticate: Bearer` header.
- Task tokens may call `/mcp` (allow the route in `security::task_scope`); they only see their repo.
- Browser requests with a disallowed `Origin` are rejected by the existing CORS check (DNS rebinding).

## B2. Tools

All tools are read-only (`annotations: {"readOnlyHint": true, "openWorldHint": false}`), have an
`inputSchema` (JSON Schema, `additionalProperties: false`) and a one-line description that says
what to use the tool for. `repo` is the repository key.

| tool | input | backing API |
|---|---|---|
| `list_repositories` | `{}` | `GET /api/repositories` (task token: just its repo via `/info`) |
| `get_tree` | `{repo, ref?, path?}` | `GET …/tree` |
| `read_file` | `{repo, path, ref?}` | `GET …/content/{*path}` |
| `list_commits` | `{repo, branch?, limit? (1–100, default 30), fromCommit?}` | `GET …/commits` |
| `get_commit` | `{repo, ref, patch? (default false)}` (`id` is an alias for `ref`) | `GET …/commits/{ref}` (without `fileEntries`) + `GET …/commits/{id}/diff` |
| `compare` | `{repo, base, head, patch? (default true)}` | `GET …/compare` |
| `list_branches` | `{repo}` | `GET …/branches` |
| `list_pulls` | `{repo, status? (open\|closed\|merged)}` | `GET …/pull-requests` |
| `get_pull` | `{repo, id}` | `GET …/pull-requests/{id}` |

Results (`tools/call`):
- Success: `{"content":[{"type":"text","text":…}], "structuredContent": <json>, "isError": false}`;
  `text` is the compact JSON (for `read_file`: the file text itself, `structuredContent` = `{path, ref, commit, size, truncated, binary, content}`).
- `read_file`: UTF-8 text up to 256 KiB; longer → first 256 KiB + `truncated: true`. Binary (not
  valid UTF-8 or contains NUL) → `binary: true` and `content: null`, with text `"Binary file, N bytes"`.
- Any text result is capped at 256 KiB (patches included) with a final line saying it was truncated.
- API error (403, 404, 400 …) → `isError: true`, text = `"<error code>: <message>"`. Not a JSON-RPC error.
- Unknown tool or input that does not match the schema → JSON-RPC error `-32602`.

## B3. Same rules, one audit row per call

- Tools run **through the existing HTTP handlers** (internal dispatch through the app router with the
  already authenticated `User` attached as an in-process request extension, so authentication is
  not repeated and no client can forge it). Permission checks, task-token scope and path rules are
  therefore exactly those of the REST API. Reads are not path-restricted today (path rules only
  restrict writes); MCP follows that — nothing readable via MCP that is not readable via REST.
- Internal sub-requests are **not** audited by `audit::observe`; instead the MCP handler writes one
  event per `tools/call`, for every actor (human or ai):
  `action = "mcp.call"`, `target` = tool name, repository = the `repo` argument (when given),
  `outcome` = `allowed` | `blocked` (sub-request 403) | `failed` (other error), `reason` = API error code,
  `details = {"tool", "ref"?, "path"?, "id"?}` — never file contents, patches or other arguments.
- `initialize`, `ping`, `tools/list` are not audited.
- OAuth JWT calls to `/mcp` are audited as `actorKind: ai` with `agent` from `azp` (trimmed to 100 characters, `oauth` if absent or unusable). REST JWT actors remain `human`.

## B4. Connecting real clients

- `docs/MCP.md` (Azerbaijani prose, commands/config in English): what the endpoint is, how to create an
  AI token, and setup for Claude Code (`claude mcp add --transport http fullrepo <url>/mcp --header
  "Authorization: Bearer <token>"`), OAuth setup for Claude Desktop / claude.ai and ChatGPT
  using the Keycloak checklist below, and a curl smoke test.
- Web: new top-level page **"Connect AI"** (route `/connect`, link in the app header/user menu):
  shows the MCP URL (`<origin>/mcp`), a form to create an AI personal token
  (`POST /api/auth/tokens` with `kind: "ai"`, `agent`, `tokenName`, `expiresInDays`), shows the raw
  token once with copyable Claude Code command and JSON config snippets, and lists the user's personal
  tokens (`GET /api/auth/tokens`, with kind/agent) with revoke (`DELETE /api/auth/tokens/{id}`).

## B5. Hardening (owner requirements, 2026-12-02)

### OAuth readiness and transport

- Public `GET /.well-known/oauth-protected-resource` and
  `GET /.well-known/oauth-protected-resource/mcp` return the same
  [RFC 9728](https://www.rfc-editor.org/rfc/rfc9728.html) document. It advertises
  `resource: "<public-base-url>/mcp"`, `authorization_servers: ["<auth.issuer>"]`,
  `bearer_methods_supported: ["header"]`, `scopes_supported: ["mcp:tools"]` by default
  and `resource_name: "FullRepo"`.
- An MCP 401 sends
  `WWW-Authenticate: Bearer resource_metadata="<public-base-url>/.well-known/oauth-protected-resource/mcp"`.
  A rejected Authorization credential adds `, error="invalid_token"`.
- JWT access tokens on `/mcp` must carry the configured MCP audience in `aud` and the required
  scope as a space-separated token in `scope`. The defaults are `<public-base-url>/mcp` and
  `mcp:tools`. JWTs with the API audience alone receive 401 on `/mcp`. REST JWT authentication
  continues to require the API audience without a scope check. Both endpoints use the configured
  issuer and ordinary FullRepo user provisioning. PATs and task tokens sent with Bearer run
  the same active-user, expiry, revocation, lineage and last-used checks as Basic. Internal
  dispatch passes the authenticated user in process.
- An otherwise valid MCP JWT missing the required scope receives HTTP 403 `insufficient_scope`
  with `WWW-Authenticate: Bearer error="insufficient_scope", scope="mcp:tools", resource_metadata="<public-base-url>/.well-known/oauth-protected-resource/mcp"`.
- The server uses one version table. `initialize` echoes any supported version and uses the
  primary version for an absent or unsupported value. Requests accept any supported
  `MCP-Protocol-Version` header. An unsupported or malformed header returns HTTP 400.

| Version | Fallback | `list_repositories` structured content |
|---|---|---|
| `2025-06-18` | Primary for `initialize` | `{repositories:[...]}`, with output schema |
| `2025-03-26` | Missing request header | Array, with output schema omitted |
| `2025-11-25` | | `{repositories:[...]}`, with output schema |

- POST replies use JSON. An omitted `Accept` or a media range allowing `application/json`
  works, including the MCP client's combined JSON and SSE header. A header excluding JSON
  returns HTTP 406. The transport remains stateless and GET/DELETE with supported or omitted versions return 405.
  [Streamable HTTP specification](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports)
- JSON-RPC errors are `-32700` for parse errors, `-32600` for invalid envelopes, `-32601`
  for unknown methods and `-32602` for unknown tools, bad arguments or invalid cursors.
  `tools/list` returns all tools on its first page, omits `nextCursor` and rejects any cursor
  because it issues none. Notifications return 202 with no body unless rejected by the transport
  or rate limit.

### Tools, permissions and limits

The registry declares each tool's name, description, input and output schemas, REST mapping,
required REST permission, read-only and destructive flags. The annotations are derived from
the flags. Every current tool is read-only and non-destructive. `list_repositories` requires
authentication, with `Access::Read` when a task token lists its own repository via `/info`.
`get_tree`, `read_file`, `list_commits`, `get_commit`, `compare`, `list_branches`,
`list_pulls` and `get_pull` require `Access::Read` (`canRead`). REST handlers enforce
authorization on every dispatch. The registry blocks calls to non-read-only tools.

JSON results include structured content and output schemas according to the version table.
[Structured content specification](https://modelcontextprotocol.io/specification/2025-06-18/server/tools#structured-content)

- `list_commits` accepts `limit` (1–100, default 30) and `fromCommit`. `nextCursor` is the last
  returned commit's parent when there is more history, otherwise null. Pass it as `fromCommit`
  on the next call.
- `list_pulls` accepts `limit` (1–100, default 30) and `offset` (default 0). It returns the
  page's `totalCount` and `nextOffset`, which is null on the final page. The ordinary REST
  list keeps its existing response and behaviour.
- `get_tree` returns at most 1,000 entries and indicates whether entries were truncated.
- `get_commit.ref` accepts a branch, tag or commit ID. A commit ID or tag retains precedence
  over a branch with the same name. The optional diff uses the resolved commit ID.
- The result limit bounds the UTF-8 text payload at a character boundary. Oversized JSON text ends
  with a truncation notice when it fits. Every tool's output schema has a truncation branch with
  `truncated: true`, a `message` with the limit and ways to narrow the request, and `partial`
  with the same capped text. `read_file` also keeps its file metadata and returns a UTF-8 prefix
  in `content` for truncated files. Invalid UTF-8 or NUL data gives `content: null`.

All settings are under `fullrepo.mcp` in the config file, with environment overrides:

| Setting | Environment variable | Default |
|---|---|---|
| `audience` | `FULLREPO_MCP_AUDIENCE` | `<public-base-url>/mcp` |
| `required-scope` | `FULLREPO_MCP_REQUIRED_SCOPE` | `mcp:tools` |
| `scopes-supported` | `FULLREPO_MCP_SCOPES_SUPPORTED` (comma-separated) | `["mcp:tools"]` |
| `calls-per-minute` | `FULLREPO_MCP_CALLS_PER_MINUTE` | `120` |
| `call-timeout` | `FULLREPO_MCP_CALL_TIMEOUT` | `30s` |
| `max-request-bytes` | `FULLREPO_MCP_MAX_REQUEST_BYTES` | `1048576` |
| `max-response-bytes` | `FULLREPO_MCP_MAX_RESPONSE_BYTES` | `262144` |

Admission uses PostgreSQL minute windows shared across server instances, keyed by token id
when present and user id otherwise. An atomic upsert admits calls within the budget. Existing
GC clears windows older than one hour. Every authenticated `tools/call` attempt consumes
budget, including invalid tool arguments. Exceeding the budget returns HTTP 429 and JSON-RPC
`-32000` (`rate_limited`). A call deadline produces a tool error with code `timeout`.
An oversized POST returns HTTP 413. Each handled call records an `mcp.call` row with outcome
`allowed`, `blocked` (denied or rate limited) or `failed` (including timeout). Audit details
are limited to `tool`, `ref`, `path` and `id`. Credentials, file contents and patches are never
taken from tool payloads for audit.

### Keycloak checklist

Deployment and end-to-end checks are pending for Keycloak 26.8.2, realm `iso`
(`https://auth.iso.com.az/realms/iso`).

- Create the optional client scope `mcp:tools` and enable its inclusion in the token's `scope`
  claim. Add an **Audience** mapper with custom audience `https://fullrepo.iso.com.az/mcp`
  and include it in the access token.
- Pre-register OAuth clients for claude.ai and ChatGPT and assign the optional scope to both.
  Register `https://claude.ai/api/mcp/auth_callback` for claude.ai and the exact redirect URI
  supplied by ChatGPT for its client. Require authorization code with PKCE S256 for both.
  Keep anonymous dynamic client registration disabled.
- Leave Keycloak's experimental RFC 8707 `resource-indicators` feature disabled. The optional
  scope and mapper supply the access token's scope and audience.
- Verify that each client discovers the protected resource, requests `mcp:tools`, completes
  PKCE, and calls `/mcp` with an access token carrying the MCP audience and scope.
