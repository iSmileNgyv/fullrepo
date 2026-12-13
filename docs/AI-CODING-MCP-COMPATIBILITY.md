# AI Coding: MCP client compatibility

Date: 2026-12-11. Repo state: `main` at `b4afe93` with uncommitted S0 runner/workspace changes (nothing pushed or
deployed). Status terms: **existing** (in `main`), **implemented (S0)** (PoC, off by default), **planned**, and
**unverified**.

## Bottom line

- **ChatGPT Plus to FullRepo connectivity is confirmed** by the owner (2026-12-11): the plugin is connected on a Plus
  account, and real chats called the tree, source, project context, search, commit and branch tools.
- **Not yet checked in a real ChatGPT chat**, each on its own: the S1 write tools, remote execution, and images.
- **Tool images reach model vision in ChatGPT Plus with the `content` shape** (owner test C, 2026-12-13, 480×320 and
  1280×800): text and image blocks only, no `outputSchema`, no `structuredContent`. With those two present (test A) the
  model saw only the structured fields. OpenAI does not document either behaviour, so it may change; S4 returns text
  evidence next to every picture.
- **Claude** has the clearest official documentation for custom MCP servers, but its OAuth flow with FullRepo is untested.

## Provider matrix

| Client | Plans (official docs) | Transport | Auth | Writes & confirmation | Images | Limits | Status with FullRepo |
| --- | --- | --- | --- | --- | --- | --- | --- |
| ChatGPT web | Help page: Business, Enterprise/Edu. Plus works in practice | SSE, Streamable HTTP | OAuth, none, mixed | Confirm writes by default; remember per chat | Display unverified; model vision not guaranteed | Not published | read tools verified on Plus; writes, execution, images unverified |
| Claude (web/desktop) | Free (1), Pro, Max, Ultra, Team, Enterprise | Streamable HTTP (443) | OAuth (CIMD/DCR/own), <=4 static headers | Per-tool approval; "Always allow" | Text & image results; vision unstated | ~150k chars, 240 s/call | unverified |
| Claude Code | N/A (CLI) | Streamable HTTP | PAT `fr_` | Client-managed | Unverified | Server limits | partly |
| Codex | N/A (CLI) | Streamable HTTP | Connector, worked on production 4 Dec | Unverified | Unverified | Server limits | partly |
| Gemini app | Unverified (3rd-party: personal, US, EN, 18+) | Unverified | Unverified | Unverified (3rd-party: confirm writes) | Unverified | Unverified | unverified |
| Gemini Enterprise | Enterprise | Streamable HTTP only | OAuth 2.0 or none | Confirm all unless `readOnlyHint` | Unverified | Max 100 enabled actions | unverified |
| Gemini API (Gemini 3) | API billing | Remote MCP not supported | N/A | N/A | N/A | N/A | unsupported |

## Protocol support is not product availability

A vendor supporting the MCP specification does not mean its consumer chat product lets a user attach a custom remote
MCP server. Plan gating, web-only availability, regional restrictions, image-handling quirks, and action blocking are
product policies outside the protocol. Compatibility must therefore be verified per client and per plan against a real
deployment, not inferred from protocol docs.

## ChatGPT details

Plus connectivity is settled by use, not by documentation:

- The owner's ChatGPT Plus account has the FullRepo plugin connected and uses its read tools in real chats.
- OpenAI's help page (`12584461`) still says: "Custom MCP server connections and full MCP support are available for
  ChatGPT Business and Enterprise/Edu customers on ChatGPT web." None of the OpenAI pages read names Plus. So the feature
  works on Plus today, without a written commitment that it stays.
- [MCP.md](MCP.md) records a ChatGPT call of the write tool `report_finding` on 2 Dec 2026, without the plan. Whether Plus
  runs, confirms or blocks `commit_files` and the other new write tools is **unverified**.

OpenAI's developer-mode page specifies SSE and Streamable HTTP, OAuth
or no auth, default confirmation for any tool lacking `readOnlyHint`, per-conversation approval memory, manual tool
refresh, and a recommendation that the first 512 characters of tool instructions be self-contained. No timeout, tool
count, or payload size limits are published, and some risky actions may be blocked outright.

## Claude details

Anthropic's official docs cover custom remote MCP on Free (one connector), Pro, Max, Ultra, Team, and Enterprise.
Connections originate from Anthropic's cloud over port 443 using Streamable HTTP. Auth supports OAuth (CIMD, DCR, or
own client with callback `https://claude.ai/api/mcp/auth_callback`) or up to four static request headers. Users approve
tools and can set "Always allow" per tool. Tool results support up to ~150,000 characters and 240 s per call, including
text and image results (whether images enter model vision is not stated). FullRepo's Keycloak OAuth client for Claude
is **existing**, but the end-to-end flow is **unverified**. Claude Code was tested earlier with a PAT (**partly**).

## Gemini details

- **Gemini app (consumer):** The official documentation page was not readable. A third-party report (3 Dec 2026) claims
  custom MCP URLs for personal accounts in the US, English, 18+, with write confirmation. Treat as **unverified**.
- **Gemini Enterprise:** Official docs specify Streamable HTTP only, OAuth 2.0 or no auth, confirmation on every action
  unless `readOnlyHint` is set, and a maximum of 100 enabled actions. Untested with FullRepo (**unverified**).
- **Gemini API:** Official docs state Gemini 3 does not support remote MCP yet (**unsupported**).

## API clients

OpenAI Responses API and Anthropic's MCP connector beta (`mcp-client-2025-11-20`) both support remote MCP servers.
They are excluded as primary targets because they incur API billing rather than using existing chat subscriptions.

## Transport and authentication of FullRepo

FullRepo exposes a stateless Streamable HTTP endpoint at `POST /mcp` (**existing**). It speaks JSON only, with no
sessions, no SSE, and `listChanged: false`. Server-enforced limits are 120 calls/min, 30 s call timeout, 1 MiB request,
and 256 KiB response. Supported auth methods (**existing**):

- **Keycloak OAuth JWT:** `aud = <base>/mcp`, scope `mcp:tools`. Primary path for hosted chat clients.
- **PAT (`fr_`):** Minted via SSO only. Works for CLI clients (Claude Code) and static-header clients.
- **Task tokens:** Scoped to one repo, one `ai/<taskRef>` branch, writable paths, and expiry; parent/child revocation.

Every MCP tool dispatches in-process to the REST handler, so permissions are checked once. Workspace/runner endpoints
are **implemented (S0)** behind `FULLREPO_RUNNERS_ENABLED=true` and `FULLREPO_RUNNERS_SIGNING_KEY`.

## MCP version 2026-07-28

FullRepo currently supports `2025-03-26`, `2025-06-18` (default), and `2025-11-25` (**existing**). It does not yet
support `2026-07-28`, which is stateless, removes `initialize`, adds `server/discover`, `resultType`, and
`ttlMs`/`cacheScope`, moves Tasks to an extension, and keeps image blocks `{type: "image", data, mimeType}`. Per the
changelog, dual-era clients fall back to `initialize` after HTTP 400 without a recognized modern error. FullRepo
returns HTTP 400 with JSON-RPC `-32600`, so fallback should work, though it is **unverified**. Native `2026-07-28`
support is **planned** for S2.

## Write operations and confirmation

ChatGPT and Gemini Enterprise require user confirmation for every tool without `readOnlyHint: true`. In S0
([src/mcp/tools/workspace.rs](../cli/crates/fullrepo-server/src/mcp/tools/workspace.rs)), one edit-test cycle costs **2 write confirmations**
(`write_workspace_file` and `start_execution`), plus 1 at setup (`create_workspace`) and 1 at teardown
(`destroy_workspace`, marked `destructiveHint: true`). Polling and reading cost 0 confirmations because `list_runners`,
`get_workspace`, `read_workspace_file`, `get_execution`, `get_execution_logs`, and `get_image_probe` all set
`readOnlyHint: true` (**implemented (S0)**).

How the design reduces confirmation friction:
- Mark every read and polling tool `readOnlyHint: true` (**implemented (S0)**).
- Rely on client approval memory (per-conversation in ChatGPT, per-tool "Always allow" in Claude).
- Batch multi-file workspace writes into one tool call (**planned**).
- One `commit_files` call changes up to 100 files, so a commit costs one confirmation (**implemented (S1)**).

## Asynchronous execution

FullRepo caps MCP calls at 30 s, while workspace commands can run up to 600 s (default 120 s). S0 splits execution into
non-blocking start and bounded long-polling (**implemented (S0)**): `start_execution` accepts `command`,
`timeoutSeconds` (1-600), and `idempotencyKey`, returning immediately. The client polls `get_execution` with
`waitSeconds` (0-20, staying below the 30 s MCP limit) and reads incremental output via `get_execution_logs` (`after`,
`limit`, `stream`). `cancel_execution` stops a running job. States are `running`, `completed` (with `exitCode`),
`failed`, `timed_out`, `cancelled`, and `lost` (never retried due to side effects). Only one execution runs per
workspace at a time. MCP `2026-07-28` Tasks extension support is **planned** if clients adopt it.

## Images and artifacts

To test visual feedback without browser automation, S0 adds `get_image_probe` ([src/image_probe.rs](../cli/crates/fullrepo-server/src/image_probe.rs)),
which generates a ~1.2 KB 480x320 PNG containing four coloured shapes and a 4-digit seed-derived number not revealed in
text. People can inspect the ground truth at `GET /api/image-probe/{seed}`.

| Stage | Description | Status |
| --- | --- | --- |
| 1. Generated | Server renders 480x320 PNG from seed | implemented (S0), verified |
| 2. Returned via MCP | Tool returns PNG image block through `POST /mcp` | implemented (S0), verified |
| 3. Shown to user | Conversational client renders image in chat UI | not reported |
| 4. Seen by model | Model reads image pixels as vision input | **verified in ChatGPT Plus** with the `content` shape (2026-12-13); failed with `outputSchema` + `structuredContent` |

S4.0 (branch `feat/s4-browser`) adds `size: "screenshot"` (1280x800, ~160 KB) and the owner acceptance procedure for
stages 3-4: [AI-CODING-S4.0-REPORT.md](AI-CODING-S4.0-REPORT.md).

OpenAI support (22 Apr 2026) states connector images are not guaranteed to reach model vision; a community report
(22 Sep 2026) saw a ~3 KB PNG display while a ~3 MiB PNG fell back to text. OpenAI Apps SDK docs note `content` and
`structuredContent` go to the model while `_meta` stays hidden. **Planned** fallbacks for S4 browser verification:
structured text evidence (aria snapshot, console errors, network), user-uploaded screenshots, or a display-only MCP
Apps widget.

## Tool registry difference 31 vs 39

Facts from this repository: the registry had 31 tools from 3 Dec 14:17 (phase K) and 39 from 3 Dec 23:46. Production ran
the 31-tool build from the 3 Dec deploy until the 4 Dec deploy. The server sends every tool to every client, filters
nothing and declares `listChanged: false`. The 8 tools added in between are `get_repo_map`, `get_dependencies`,
`find_references`, `get_impact`, `get_code_context`, `get_changes_since`, `check_freshness` and `read_files`.

**Hypothesis, not confirmed:** ChatGPT showed a tool list it had stored before the 4 Dec deploy. OpenAI describes such a
stored list ("ChatGPT uses a shared snapshot of the available tools and inputs until an admin reviews and publishes an
update"), but for workspaces; the pages do not say how personal accounts behave. The live plugin was not inspected.
To confirm it: count the plugin's tools, select Refresh, count again. 31 and then 39 or more confirms it. 39 before
the refresh disproves it for today.

## Getting new tools into an existing plugin

The server has nothing to switch on: after a deploy, `tools/list` returns the new tools at once. Every client decides
itself when it asks again.

| Step | Action | Source |
| --- | --- | --- |
| 1 | Make sure the server the plugin points to runs the new version: `tools/list` must return 42 tools ([MCP.md](MCP.md), curl section). S1 is deployed since 2026-12-11 (`010c3e4`), so production returns 42 | FullRepo |
| 2 | Personal account: open https://chatgpt.com/plugins, open the FullRepo connection, select **Refresh** | [connect-chatgpt](https://developers.openai.com/apps-sdk/deploy/connect-chatgpt) |
| 3 | Check that the shown metadata changed: `create_branch`, `commit_files` and `create_pull` are listed, 42 tools | same page |
| 4 | If a tool is listed but off, turn it on in the connection's details page | [developer-mode](https://developers.openai.com/api/docs/guides/developer-mode) |
| 5 | Start a **new conversation**. OpenAI: "Start a new conversation and rerun the affected tests" | connect-chatgpt |
| 6 | Only if the tools are still missing: disconnect and connect again. If that fails too, delete the plugin and add it again with the same URL | fallback, not from OpenAI's refresh text |

- Reconnecting or signing in again is **not** needed for new tools: URL, OAuth client and the `mcp:tools` scope are the same.
  OpenAI names recreation for changed OAuth metadata (`offline_access`), not for new tools.
- Business and Enterprise: an admin uses Admin Console, **Plugins**, **Manage Legacy Apps**, the app's menu, **Tool
  control**, **Refresh**. With "Use dynamic tools" on, each member's connection discovers its own tools.
- **Not stated by OpenAI:** whether new tools are switched on automatically in a personal account, whether ChatGPT reacts
  to `notifications/tools/list_changed`, and what a call to a tool missing from the stored list returns. Step 2 was not
  performed by us; button names can differ.
- Old tools keep their names and arguments, so a plugin with an old list keeps working until the refresh.

## Capability status

| Capability | Status | Notes |
| --- | --- | --- |
| ChatGPT Plus connection and read tools | verified by the owner | Real chats, 2026-12-11 |
| `create_branch`, `commit_files`, `create_pull` | implemented (S1) | Tested against the server; unverified in ChatGPT |
| Stateless Streamable HTTP `POST /mcp` (42 tools with S1) | existing | Versions 2025-03-26, 2025-06-18, 2025-11-25 |
| Keycloak OAuth, PAT `fr_`, task tokens | existing | Permissions checked once in REST handlers |
| Workspace & runner lifecycle + 11 MCP tools | implemented (S0) | Off by default; 53 total tools when enabled |
| Sandbox isolation (Docker, no net, tmpfs, O_NOFOLLOW) | implemented (S0) | Tested on macOS Docker Desktop; rootless Linux untested |
| Image probe tool & REST ground-truth endpoint | implemented (S0) | Stage 4 verified in ChatGPT Plus with variant `content` (S4.0) |
| MCP `2026-07-28` (`server/discover`) | planned | S2; dual-era fallback untested |
| Repo checkout and commit from a workspace | planned | S3 |
| Browser in native sessions (Playwright), screenshots as `content` images & text evidence | implemented, branch | S4; ChatGPT acceptance pending |
| Checkpoint document bound to workspace/task | planned | S5; scope decided by the owner on 2026-12-11 |

## Acceptance procedure with a real client

### ChatGPT Plus: workspaces and images

The write tools have their own, shorter procedure in the [S1 report](AI-CODING-S1-REPORT.md#acceptance-with-chatgpt-plus).

**Prerequisites:** A separately authorized public HTTPS test deployment (not production) with
`FULLREPO_RUNNERS_ENABLED=true`, a 32-byte Base64 `FULLREPO_RUNNERS_SIGNING_KEY`, a configured Keycloak OAuth client,
and one enrolled `fullrepo-runner` allowed on a test repository.

1. Sign in to ChatGPT web on the Plus account that already has the FullRepo plugin.
2. Add the test deployment's `https://<test-host>/mcp` connector and complete Keycloak OAuth sign-in.
3. Refresh the connector's tools and verify the tool count is **53** (42 with S1 + 11 S0 workspace/probe tools).
4. Run the calculator scenario prompt: ask the model to list runners, create a Python workspace, write a calculator
   module and failing unittest, run tests, fix the bug, re-run until passing, and destroy the workspace.
5. Run the image probe with two fresh seeds: pick a new seed, call `get_image_probe`, and ask the model to describe
   only what it sees (no guessing). Open `https://<test-host>/api/image-probe/{seed}` while signed in via SSO and
   compare the 4-digit number and four coloured shapes. Repeat with a second seed.
6. Record plan, region, date, model, total confirmations, whether approval memory worked, and any errors or blocks.

### Claude and Gemini differences

- **Claude:** Add the connector in Claude web/desktop via OAuth (`https://claude.ai/api/mcp/auth_callback`) or static
  headers. Test "Always allow" on `write_workspace_file` and `start_execution`, then run steps 3-6.
- **Gemini Enterprise / app:** Confirm whether custom MCP is available on the target account/region. In Gemini
  Enterprise, verify that all 53 tools stay under the 100-action cap and that `readOnlyHint` tools skip confirmation,
  then run steps 3-6.

## Results template

| Date | Client & plan | Region | Model | Custom MCP available | Tool count | Calculator scenario | Confirmations | Image stage 3 (UI) | Image stage 4 (vision) | Errors / notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| YYYY-MM-DD | ChatGPT Plus | | | | /53 | | | | | |
| YYYY-MM-DD | Claude Pro | | | | /53 | | | | | |
| YYYY-MM-DD | Gemini (app/Ent) | | | | /53 | | | | | |

## Sources

- https://help.openai.com/en/articles/12584461-developer-mode-and-full-mcp-connectors-in-chatgpt-beta
- https://help.openai.com/en/articles/11487775-connectors-in-chatgpt
- https://developers.openai.com/apps-sdk/deploy/connect-chatgpt
- https://developers.openai.com/api/docs/guides/developer-mode
- https://developers.openai.com/apps-sdk/build/mcp-server
- https://community.openai.com/t/1375446
- https://community.openai.com/t/1399928
- https://claude.com/docs/connectors/custom/remote-mcp.md
- https://claude.com/docs/connectors/building.md
- https://docs.cloud.google.com/gemini/enterprise/docs/connectors/custom-mcp-server/set-up-custom-mcp-server
- https://modelcontextprotocol.io/specification/2026-07-28/changelog
- https://stas.run/en/guides/gemini-custom-mcp-connector (third-party report, 3 Dec 2026, unverified)
