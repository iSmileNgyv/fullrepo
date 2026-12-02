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
| `get_commit` | `{repo, id, patch? (default false)}` | `GET …/commits/{ref}` (without `fileEntries`) + `GET …/commits/{id}/diff` |
| `compare` | `{repo, base, head, patch? (default true)}` | `GET …/compare` |
| `list_branches` | `{repo}` | `GET …/branches` |
| `list_pulls` | `{repo, status? (open\|closed\|merged)}` | `GET …/pull-requests` |
| `get_pull` | `{repo, id}` | `GET …/pull-requests/{id}` |

Results (`tools/call`):
- Success: `{"content":[{"type":"text","text":…}], "structuredContent": <json>, "isError": false}`;
  `text` is the compact JSON (for `read_file`: the file text itself, `structuredContent` = `{path, ref, commit, size, truncated}`).
- `read_file`: UTF-8 text up to 256 KiB; longer → first 256 KiB + `truncated: true`. Binary (not
  valid UTF-8 or contains NUL) → no bytes, text `"Binary file, N bytes"`.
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

## B4. Connecting real clients

- `docs/MCP.md` (Azerbaijani prose, commands/config in English): what the endpoint is, how to create an
  AI token, and setup for Claude Code (`claude mcp add --transport http fullrepo <url>/mcp --header
  "Authorization: Bearer <token>"`), Claude Desktop / claude.ai and ChatGPT (custom connectors need
  OAuth — not supported yet; note it as the next step), plus a curl smoke test.
- Web: new top-level page **"Connect AI"** (route `/connect`, link in the app header/user menu):
  shows the MCP URL (`<origin>/mcp`), a form to create an AI personal token
  (`POST /api/auth/tokens` with `kind: "ai"`, `agent`, `tokenName`, `expiresInDays`), shows the raw
  token once with copyable Claude Code command and JSON config snippets, and lists the user's personal
  tokens (`GET /api/auth/tokens`, with kind/agent) with revoke (`DELETE /api/auth/tokens/{id}`).
