# O0 — Agent efficiency: architecture audit

Date: 2026-12-13. Repo state: `main` at `d23513e` (0.5.0 server, web 0.5.1). Audit only: no application source was
changed, nothing was deployed, no production credential or database was used. Companion documents:
[O0-EFFICIENCY-BASELINE.md](O0-EFFICIENCY-BASELINE.md), [OPTIMIZATION-ROADMAP.md](OPTIMIZATION-ROADMAP.md),
[O1-IMPLEMENTATION-PLAN.md](O1-IMPLEMENTATION-PLAN.md). Raw evidence: [o0-evidence/](o0-evidence/).

Status words: **exists** (in `main`, covered by tests), **partial**, **missing**, **verified** (checked in this audit
by running it), **inferred** (read from code or artifacts, not run), **unverified**.

## 1. Summary

1. FullRepo is not short of tools. It has 72 MCP tools (45 core + 27 runner/workspace/browser), and the inner path is
   fast. On a local debug build an MCP round trip takes 6 ms (p50) for `ping` and 13 ms for an authorised read tool.
   A no-op command on a native device completes in 386 ms through MCP (**verified**, baseline §3).
2. The failed acceptance spent about **90 % of its wall time between commands**, not in them. The device recorded
   21 commands in 27.7 min, with 171.6 s of execution. 19 of the 21 commands ran in under 2 s. Consecutive short
   commands were about 9 s apart, which is the client's per-turn latency (baseline §2).
3. The main cost driver is the **number of model turns and write confirmations**. Every command takes ≥ 2 MCP calls
   (`start_execution` + `get_execution`), and every `start_execution` is a write tool, so ChatGPT asks for
   confirmation unless the chat remembers approval. Running 10 inspection commands one by one cost 20 calls and
   3.65 s locally. The same 10 commands as one shell script cost 2 calls and 0.37 s (**verified**).
4. Several failures were **configuration, not platform**. The device shared three test directories, and none was the
   FullRepo checkout. The share the AI used (`s5-handoff-acc`) has `browser: false`. So the workspace file tools could
   not see the FullRepo sources, and the browser tools were refused. The AI fell back to `cd …/FullRepo && …` shell
   commands. The project has no script for a local Keycloak test realm, and no Playwright suite against the real
   Rust API: `web/tests` runs against a mock (`web/tests/fixture.mjs`).
5. Real platform gaps:
   - no structured multi-step execution;
   - a dev server occupies a session's only execution slot;
   - no multi-file write in a workspace;
   - no way to pass a local secret to the browser without the model seeing it;
   - no artifact listing in MCP;
   - execution events never reach webhooks or MCP;
   - a 94 KB `tools/list` payload.
6. MCP Events is relevant only as **webhook delivery to ChatGPT (Work chats and dots)**. It needs
   protocol `2026-07-28` or an `initialize`-era server that declares `events`, persistent subscriptions, and
   Standard Webhooks signing. FullRepo's webhook signer differs. This belongs late in the roadmap (§4.9).

## 2. Component map (as built)

| Layer | Files | Role |
| --- | --- | --- |
| MCP endpoint | `cli/crates/fullrepo-server/src/mcp.rs` | Stateless JSON-RPC over `POST /mcp`, no SSE, no sessions, `listChanged:false`; versions 2025-03-26 / 2025-06-18 (default) / 2025-11-25 (`mcp.rs:20-35`) |
| Tool registry | `src/mcp/tools.rs`, `src/mcp/tools/workspace.rs`, `src/mcp/tools/authoring.rs` | Static `Tool` table; each tool is a thin proxy to an in-process REST route (`tools.rs:51-73`, dispatch `tools.rs:1017-1130`) |
| REST API | `src/*.rs` (axum) | Authorisation (`repositories::authorized`) happens here, once, for REST and MCP alike |
| Runner gateway | `src/runners.rs`, `src/runners/workspaces*.rs`, `src/runners/schema.sql` | WebSocket `/runner/v1` to sandbox runners and native devices; workspaces, executions, logs |
| Native agent (`fr agent`) | `cli/crates/fullrepo-runner/src/{agent,native,browser}.rs`, `browser/driver.mjs` | Deterministic executor: detached supervisor per command, spool files, Playwright driver per session |
| Sandbox helper | `cli/crates/fullrepo-sandbox-helper/src/fsops.rs` | No-follow file operations shared by sandbox and native |
| Handoff | `src/checkpoints.rs`, `src/task_tokens.rs`, `src/tasks.rs` | S5 checkpoints (immutable, server-verified freshness), task tokens |
| Automation / events | `src/automations*.rs`, `src/webhooks.rs` | Repository automations (cron, push, pull) and signed webhooks with retries |
| Web UI | `web/` (Next.js 16) | BFF cookie session through `/auth/*` (`src/web_auth.rs`); Playwright tests against a fixture server |

## 3. Findings by area

### 3.1 MCP registry, schemas, dispatch, timeouts, response limits

- **Transport** (**exists**): `handle` (`mcp.rs:199-319`) accepts one JSON-RPC object per POST. A JSON-RPC batch
  array is rejected as `Invalid request` (`mcp.rs:231-236`). `GET`/`DELETE /mcp` return 405 (test at
  `mcp.rs:500-513`), so there is no server push of any kind.
- **Limits** (`config.rs:95-110`, **exists**):
  - 120 calls/min per token, enforced by a PostgreSQL upsert per call (`mcp.rs:321-336`);
  - one global 30 s call timeout (`mcp.rs:349-384`);
  - 1 MiB request, 256 KiB response.
- **Response encoding**: `json_result` (`tools.rs:1523-1530`) sends the same JSON as text content and as
  `structuredContent`. The 2025-06-18 spec recommends the text copy, but the wire payload can reach about 2× the
  256 KiB limit, which applies to the text only. Measured: 2 `get_execution_logs` pages of 20 entries carried
  613 KB (**verified**, baseline §3). Browser tools deliberately omit `structuredContent`, so that ChatGPT's vision
  sees the image (`workspace.rs:490-528`).
- **Validation**: `Tool::accepts` (`tools.rs:826-954`) is a hand-written subset of JSON Schema: required, `oneOf`,
  `dependentRequired`, scalar types, flat arrays of objects. Any new batch tool with nested arrays of objects
  (steps containing arrays) needs this validator extended, or the REST handler must validate fully. The second
  option is the existing pattern: `save_checkpoint`'s nested summary is checked in REST (`tools.rs:932-942`).
- **Catalogue size**: `tools/list` is 94,260 bytes for 72 tools: 47 annotated `readOnlyHint:true`, 25 writes
  (**verified**). The server instructions add 4.7 KB at `initialize`. Gemini Enterprise caps enabled actions at
  100 (docs/AI-CODING-MCP-COMPATIBILITY.md).
- **Audit**: every call writes one audit row (`mcp.rs:386-424`). The row has no duration, so real AI sessions
  cannot be measured from the server today.

### 3.2 Native and sandbox workspace execution

- **Sandbox** (S2/S3, **exists**): copies a commit into an isolated workspace; profiles python/node/rust/php;
  `network: none|registries`; TTL ≤ 240 min; command timeout ≤ 600 s (`workspaces.rs:33-39`).
- **Native** (S3.1, **exists**): a session on a directory the device owner shared (`fr agent share`). Nothing is
  copied. Commands run as the device account with its permissions: "not a sandbox"
  (`fullrepo-runner/src/native.rs:1-11`). TTL ≤ 7 days; timeout ≤ 86,400 s (`server/.../native.rs:28-34`).
- **Boundary**: the file tools are confined to the shared root without following links (`fsops::Root`). A
  command's working directory is checked the same way, but "the command itself may go anywhere"
  (`fullrepo-runner/src/native.rs:647-656`). The acceptance run relied on this by `cd`-ing into the unshared FullRepo
  checkout. That is by design, but it bypasses the per-project `write/exec/browser` flags as a scoping tool.

### 3.3 Execution lifecycle, cancellation, recovery, idempotency

- **States**: `running, completed, failed, timed_out, cancelled, lost`, plus `interrupted` reported by native
  (`runners/schema.sql:57-79`; `workspace.rs:43-47`).
- **One at a time**: the unique partial index `executions_running_idx ON (workspace_id) WHERE status='running'`
  (`schema.sql:78-79`) serialises each workspace. A second start answers `409 execution_running` (**verified**).
- **Idempotency** (**exists, verified**): `idempotencyKey` is unique per workspace (`schema.sql:80-81`). A repeat
  returns the first execution (`workspaces.rs:1161-1216`).
- **Rate**: 30 execution starts/min per user across workspaces (`workspaces.rs:1151-1174`, `config.rs:404-421`).
- **Waiting**: `get_execution waitSeconds` ≤ 20. The server polls PostgreSQL every 300 ms (`workspaces.rs:1279-1310`)
  and returns a 4,000-character `logTail` (`TAIL_CHARS`, `workspaces.rs:39`). Logs are paged 1–20 entries of
  ≤ 8 KB (`workspaces.rs:1319-1364`). The full native output stays on the device (256 MiB per stream, 24 h) and is
  read with `read_execution_output` (`fullrepo-runner/src/native.rs:40-46`).
- **Cancellation**: `cancel_execution` sends `JobCancel` and waits up to 6 s (`workspaces.rs:1366-1410`).
- **Recovery** (**exists**): the supervisor writes `exit.json`, `pgid` and `progress.json` to `runs/<job>`. After an
  agent restart, `recoverable()`/`resume()` follow the job again, or report it `interrupted`/`lost`. Nothing is ever
  re-run (`fullrepo-runner/src/native.rs:721-783`). This matches the "never auto-retry uncertain side effects" rule
  and must be preserved by any batch.
- **Process groups**: when a command ends, the supervisor SIGKILLs its whole process group
  (`fullrepo-runner/src/native.rs:1110-1222`, line ~1202). So `npm run dev &` dies with the command that started it.
  Only processes that leave the group (`docker compose up -d`, `setsid`) survive. This is the root of the "service"
  gap (§3.10).

### 3.4 Sequential and parallel execution

- **Sequential**: only one command per call. A shell script (`a && b && c`) already gives sequencing in one
  execution, but its result is one exit code and one mixed 4 KB tail. There are no per-step exit codes, durations
  or stop/continue policy (**missing**).
- **Parallel**: possible today across **sessions**. Several sessions may open on the same project: 16 per device
  (`fullrepo-runner/src/native.rs:38`), 16 native sessions per user (`server/.../native.rs:32`). Each session runs
  one execution, but there is no guard against two sessions writing the same files (**partial**, **inferred**).
  Inside one session there is no parallelism.

### 3.5 Repository and native workspace file operations

- **Repository side** (**exists**): `read_file` (`knownHash` → `unchanged`), `read_files` (20 items, symbols, byte
  budget), `get_code_context`, `get_changes_since`, `check_freshness`. Measured: 5 files cost 5 calls / 141 ms
  separately and 1 call / 159 ms batched, for the same bytes (**verified**).
- **Workspace side**: `read_workspace_file` (one file, ≤ 256 KiB, `encoding: base64` ≤ 128 KiB),
  `read_workspace_file_range` (native), `list_workspace_files`, `search_workspace`, `edit_workspace_file`
  (several edits, one file), `write_workspace_file`, `delete_workspace_file`. The agent already implements
  `fs.read_many` (`fullrepo-runner/src/protocol.rs:64`). The server uses it only to compute changes
  (`source.rs:213`); no MCP tool reads several workspace files at once (**missing**). There is no `knownHash` on
  workspace reads (**missing**).

### 3.6 Atomic commits and guarded writes

- `commit_files` (≤ 100 changes, one atomic commit, `expectedParentCommit` → `branch_head_mismatch` with
  `currentHead`) and `commit_workspace` (changes since the base, same rule/secret checks) **exist**
  (`mcp/tools/authoring.rs:40-66`, `workspace.rs:286-304`).
- Workspace writes take `expectedHash` per file (**exists**). There is no multi-file workspace write (**missing**).

### 3.7 Search, graph, symbols, dependencies, context

**Exists**, mature, benchmarked in `benchmarks/{graph,context,mcp}` (search, `get_repo_map`, `get_dependencies`,
`find_references`, `get_impact`, `get_code_context` with budget, freshness by hash). These work on **committed**
refs only: a native session's uncommitted edits are invisible to them until committed. That is a design boundary,
not a defect.

### 3.8 Browser

- **Exists** (S4): Playwright per native session (`fullrepo-runner/src/browser.rs`); tools navigate, screenshot,
  inspect (aria/text/html/layout), interact, console, network and close (`workspace.rs:357-443`).
- **Restrictions**:
  - loopback plus origins the owner listed (`browser.rs:1-9`);
  - a profile per project, whose cookies persist between sessions;
  - one operation ≤ 23 s, inside the 25 s job (`browser.rs:31`);
  - screenshots stay on the device and only a bounded copy is returned.
- **Gaps**:
  - one operation per MCP call (**missing**: sequences);
  - `browser_interact value` is model-visible, so typing a test password exposes it to the model and audit
    (**missing**: secret reference resolved on the device);
  - no capture of an evidence bundle (**missing**).

### 3.9 HTTP requests

No HTTP client tool (**missing by design**). The options are `curl` in an execution, or `browser_network`, which
observes page requests. An MCP HTTP tool on a device would be an SSRF and credential-exfiltration surface. This
audit recommends not building one (§4.6 of the roadmap).

### 3.10 Long-running development services

- **Missing** as a concept. A dev server must hold an execution until its timeout (≤ 24 h native), which blocks the
  session's only slot, or detach with `setsid`/`nohup`. The second way escapes cancellation, session end and
  cleanup.
- There is no readiness wait, port check or service list. Docker Compose services survive because the Docker daemon
  owns them, and FullRepo does not track them either.

### 3.11 Logs, screenshots, outputs, retention

- Execution logs live in PostgreSQL, ≤ 1 MiB per execution (`runners.rs:54`). Rows and logs are deleted after
  `retention_days` (default 30; `runners.rs:1595`).
- Native spool: 24 h, 2 GiB per device (`fullrepo-runner/src/native.rs:43-44`). Screenshots: 24 h, 512 MiB
  (`browser.rs:37-48`).
- A REST download route exists, `GET …/workspaces/{id}/artifact?path=` (`workspaces.rs:929-956`), but no MCP tool
  lists or summarises artifacts (**partial**).

### 3.12 Tasks, automation, checkpoints, webhooks, events

- **Checkpoints** (S5, **exists**): immutable, private, and server-verified (branch, workspace, executions)
  (`checkpoints.rs:1-11`). They are the right carrier for "where a long batch got to" across clients, and need no
  new storage.
- **Automations** (**exists**): triggers `pull.opened|pull.updated|push`, a claim/complete queue
  (`automations.rs:27`).
- **Webhooks** (**exists**): 15 repository events, retries 60 s→12 h, SSRF guard for private addresses
  (`webhooks.rs:39-58`, `:86-132`). They are signed with `X-FullRepo-Signature` = HMAC over the body
  (`webhooks.rs:1110-1113`). That is not the Standard Webhooks profile (`webhook-id.timestamp.body`) that MCP Events
  requires. No execution, workspace or batch event exists (**missing**).
- **MCP events/notifications**: none. Stateless JSON only (§3.1).

### 3.13 Authentication, authorisation, sharing

- Keycloak JWT (MCP audience and scope), PATs (`fr_…`, bcrypt with an in-memory verify cache, `auth.rs:464-479`),
  task tokens (one repo, one branch, writable paths, expiry).
- Every MCP tool dispatches to REST, so per-route permission checks apply (`tools.rs:62-73`).
- Workspaces are private to their creator (`w.user_id=$2`) and to the task token (`workspaces.rs:1254-1271`).
- Runner enrolment requires an SSO user. A PAT is refused with `sso_required` (**verified**).
- Native exec, PTY and browser are per-project flags owned by the device owner.
- A batch must re-check all of these **per step**, not only at creation (O1 plan §5).

### 3.14 Agent protocol and release

- Runner protocol `PROTOCOL = 1`. The agent advertises capability strings (`exec.run`, `fs.read_many`,
  `browser.op`, `project:…`; `protocol.rs:48-88`), and the server refuses features a runner did not advertise.
- New agent features can therefore be added without a protocol bump: advertise a new capability, and keep the old
  path for old agents.
- The installed agent on the device is 0.3.0 while the server is 0.5.0. They interoperated in the benchmark
  (**verified**). Server-side features (O1) need no agent release.

## 4. Capability matrix

| Capability | Existing implementation | Gap | Proposed change | Priority | Evidence |
| --- | --- | --- | --- | --- | --- |
| Multi-step execution | `start_execution` + shell `&&` | No per-step exit/duration/tail, stop policy, one confirmation for N steps | O1 `run_batch` / `get_batch`, server-driven steps over existing executions | P0 | `workspaces.rs:1062-1251`; baseline §3 (20 vs 2 calls) |
| Start-and-wait | `get_execution waitSeconds≤20` | Short commands always cost 2 calls | O1: `waitSeconds` on `start_execution` and `run_batch` | P0 | `workspaces.rs:1279-1310`; noop = 2 calls |
| Long-poll efficiency | 300 ms DB poll, 20 s max | None material (2 calls for 6 s vs 13 with 0.5 s polling) | Keep; document long-poll in instructions | — | baseline §3 |
| Idempotency | `idempotencyKey` per workspace | None for single executions | Derive step keys from the batch key | P0 (in O1) | `schema.sql:80-81`; verified |
| Recovery without retry | Supervisor + `resume()`; `lost`/`interrupted` | Batch must stop, not continue, after an uncertain step | O1 stop rule | P0 (in O1) | `native.rs:721-783` |
| Parallel execution | Several sessions per project | No write guard between sessions | Absorbed into O5 (services) + docs; no generic DAG engine | P2 | `native.rs:38`; `schema.sql:78` |
| Dev services | Long execution or `setsid` | Blocks the slot or escapes cleanup; no readiness | O5 `service` executions outside the one-slot rule, readiness probe, stop at session end | P1 | `native.rs:~1202` (group kill) |
| Workspace bulk read | `read_workspace_file` (one) | N calls for N files; no `knownHash` | O2: `read_workspace_files` (≤ 20, uses agent `fs.read_many`), `knownHash` | P1 | `protocol.rs:64`; `source.rs:213` |
| Workspace bulk write | `edit_workspace_file` (one file) | N confirmations for N files | O3: `edit_workspace_files` (≤ 50 files, hash pre-check for all) | P1 | `workspace.rs:202-236` |
| Repository read/write batching | `read_files`, `commit_files`, freshness | — | None | — | `benchmarks/mcp/results/2026-12-03` |
| Context caching | knownHash, `check_freshness`, `get_changes_since` | Workspace reads lack it | Fold into O2; no server-side agent memory (boundary rule) | P2 | `tools.rs:143-211` |
| HTTP testing | `curl` via execution | No structured assertions | Project scripts inside O1 batches; no HTTP tool | Removed | §3.9 |
| Browser sequences | 7 single-op tools | One call per click | O7: `browser_batch` after O1/O5/O8, if O12-lite still shows browser call volume | P3 | `workspace.rs:357-443` |
| Browser secrets | `value` in tool args | Model sees test passwords | O7: `valueFrom: {env: NAME}` resolved on the device from the agent environment or project env file | P1 (security) | `workspace.rs:392-416` |
| Real-API UI tests | Playwright against `fixture.mjs` | No real-backend journey suite | Project work (P0-project): `web/tests/real/` + local auth stack script | P0 (project) | `web/playwright.config.ts`; `web/tests/fixture.mjs` |
| Local auth stack | `deploy/keycloak/register-clients.sh` targets a shared stack | No self-contained local realm for tests | Project work: compose profile + realm import with a test user | P0 (project) | `deploy/keycloak/register-clients.sh:12-30` |
| Artifacts | REST `/artifact`, base64 read ≤ 128 KiB, file ranges | No listing or summary; native artifacts only as files | O8: `artifacts` globs on batch steps (path, size, sha256), retrieved by existing reads | P1 | `workspaces.rs:929-956` |
| Execution events | None | No `execution.finished` anywhere | O9a: execution/batch events into existing webhooks; O9b: MCP Events (webhook) | P2 / P3 | `webhooks.rs:39-55` |
| MCP catalogue size | 72 tools, 94 KB | Large fixed context, every session | O11: shorter descriptions, optional tool sets by URL | P2 | baseline §3 |
| Wire size | text + `structuredContent` | Up to about 2× the limit on the wire | O11: measure per client, keep spec behaviour by default | P3 | `tools.rs:1523-1530` |
| Server-side metrics | Audit row per call | No duration | O1 (small): `durationMs` in MCP audit details | P0 (in O1) | `mcp.rs:386-424` |
| Checkpoints | S5 | — | Batches appear in checkpoint `verified.executions` automatically (they are executions) | — | `checkpoints.rs` |
| Cleanup of test resources | Session end kills the group; nothing tracks Docker | Containers outlive the run | Project script `down` step in the same batch; O5 services own their stop | P1 | 2 containers left running (baseline §2) |

## 5. Failed UI acceptance: which steps can be consolidated today

| # | Step | What happened / what exists | Consolidation today | Limitation type |
| --- | --- | --- | --- | --- |
| 1 | Discover MacBook | `list_runners` | 1 call | — |
| 2 | Locate repository | FullRepo checkout **not shared**; the AI used `s5-handoff-acc` and `cd` outside it | Owner: `fr agent share ~/IdeaProjects/FullRepo --allow-exec --allow-browser` | Project/device configuration |
| 3 | Branch and working tree | Shell `git status` (FullRepo VCS has `fr status`) | One script with 2–6 | — |
| 4 | Disk and resources | `df`, `docker system df`, `sysctl` | Same script | — |
| 5 | Containers and artifacts | `docker ps`, `ls target` | Same script | — |
| 6 | Isolated PostgreSQL | Container `fullrepo-test-pg` (127.0.0.1:55432) started | `docker compose -p <rid> up -d` in a script | Missing project script |
| 7 | Local Keycloak | Container `fullrepo-ui-audit-kc` (127.0.0.1:18082); the repo has no local realm import | Needs project config (realm JSON with a test user) | Missing project configuration |
| 8 | Build Rust | `cargo build` ≈ 136 s (device record 19:25:30Z; debug binary mtime 23:27 local) | One step | — |
| 9 | Build Next.js | ≈ 27 s step (inferred) | One step | — |
| 10 | Start services | Must hold an execution or detach | Not cleanly: **FullRepo gap** (services) | Platform |
| 11 | Health | `curl --retry` | One step | — |
| 12 | Browser login | Share had `browser:false`, so the browser tools were refused; a typed password would be model-visible | Owner enables browser; secret handling is a **FullRepo gap** | Config + platform |
| 13 | Test all routes | Many `browser_*` calls, 1 operation each | Project Playwright suite in 1 execution (does not exist yet) | Missing project tests; secondary platform gap |
| 14 | Errors, layout, screenshots | Browser tools per page | The same Playwright run writes JSON + screenshots | Project |
| 15 | Consolidated report | The model assembles it from many results | Batch summary + artifacts: **FullRepo gap** (O1/O8) | Platform |
| 16 | Clean up own resources | **Not done**: both containers still running after the run | `down` step with `--label`/project name | AI orchestration + project script |

**External limits, not fixable by FullRepo:**
- ChatGPT's per-turn latency, about 9 s between tool calls (measured gaps);
- write-tool confirmation prompts (product policy);
- ChatGPT's own tool and response handling;
- MCP Events available only in Work chats, desktop with Cloud, and dots.

FullRepo can only reduce the **number** of turns and confirmations.

## 6. Verified constraints that shape every proposal

- Keep all 72 tools. New tools are additive, and old agents keep working because the features are server-side.
- Every new operation runs through the same REST authorisation, and re-checks per step and per file.
- Never re-run after `lost`/`interrupted`; idempotency keys on every write.
- No LLM in FullRepo or FR Agent; no agent memory or cache in FullRepo (hash-based freshness only).
- No new orchestration language: steps are shell commands that call the project's own `make`/`npm`/`cargo`/
  `docker compose`.

## 7. Unverified assumptions and blockers

- MCP call counts of the real ChatGPT session are **estimated**: production audit rows were not read, by rule.
  Execution counts and timings are measured from the device's `~/.fullrepo-agent/runs`.
- Attributing the 19:09–19:37Z device session `…XX6QC5` to the reported acceptance is **inferred** from timing:
  container start times and the debug binary mtime match.
- Whether ChatGPT dots can use a **custom** MCP server is **unverified**. OpenAI's dots help page names only
  "supported" plugins.
- The ChatGPT callback-verification error code (`-32015`) differs from the SEP draft summary (`-32027`). Verify at
  implementation time.
